package dtt.a800s.library

import androidx.compose.ui.graphics.ImageBitmap
import dtt.a800s.T0
import dtt.a800s.TestRig
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ClipFile
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.library.ThumbnailCache
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

private val UP = ConnectionState.Connected(1, T0)

@OptIn(ExperimentalCoroutinesApi::class)
class ThumbnailCacheTest {
    private val parent: File = Files.createTempDirectory("thumbs").toFile()
    private val dir get() = File(parent, "thumbs")

    @AfterMethod
    fun tearDown() { parent.deleteRecursively() }

    /** Answers when the test says so ([held]), else at once; [answer] by path. */
    private class Camera(rig: TestRig) : CameraRepository by rig.fake {
        val asked = mutableListOf<String>()
        val held = HashMap<String, CompletableDeferred<Unit>>()
        var answer: (String) -> ByteArray? = { it.toByteArray() }
        override suspend fun thumbnail(path: String): ByteArray? {
            asked += path
            held[path]?.await()
            return answer(path)
        }
        fun hold(f: ClipFile) = CompletableDeferred<Unit>().also { held[f.path] = it }
    }

    private var cameraId: String? = "camera-a"
    private val link = MutableStateFlow<ConnectionState>(UP)
    private var online: Boolean
        get() = link.value is ConnectionState.Connected
        set(up) { link.value = if (up) UP else ConnectionState.Connecting(1) }
    private var now = 1_000_000_000L

    private fun TestScope.cache(camera: Camera, memory: Long = 100L shl 20, disk: Long = 1L shl 20, decode: (ByteArray) -> ImageBitmap? = { FakePicture(it) }): ThumbnailCache {
        val d = StandardTestDispatcher(testScheduler)
        return ThumbnailCache(camera, { cameraId }, link, dir, backgroundScope, memory, disk, d, d, { now += 1_000; now }, decode)
    }

    private fun file(n: Int, growing: Boolean = false) = clip(n, growing = growing).files[0]

    private fun reset() { cameraId = "camera-a"; online = true; dir.deleteRecursively() }

    @Test
    fun aPictureIsFetchedOnceThenComesFromMemoryAndStorage() = runTest {
        reset()
        val camera = Camera(TestRig(this))
        val cache = cache(camera)
        val f = file(1)
        assertNull(cache.peek(f))
        val p = assertNotNull(cache.picture(f))
        assertSame(p, cache.peek(f), "a tile draws it in its first frame")
        assertSame(p, cache.picture(f))
        cache.trimMemory()
        assertNull(cache.peek(f))
        assertNotNull(cache.picture(f))

        // A new process without the camera.
        online = false
        val later = cache(camera)
        assertEquals(f.path, String((later.picture(f) as FakePicture).jpeg))
        assertNull(later.picture(file(2)), "not kept, and nobody to ask")
        assertEquals(listOf(f.path), camera.asked)

        // Another camera's file of the same name is another picture.
        cameraId = "camera-b"
        assertNull(later.peek(f))
        assertNull(later.picture(f))
    }

    @Test
    fun askersShareOneFetchAndOneLeavingDoesNotEndIt() = runTest {
        reset()
        val camera = Camera(TestRig(this))
        val cache = cache(camera)
        val gate = camera.hold(file(1))
        val leaving = launch { cache.picture(file(1)) }
        val staying = async { cache.picture(file(1)) }
        runCurrent()
        leaving.cancel()
        runCurrent()
        gate.complete(Unit)
        assertNotNull(staying.await())
        assertEquals(1, camera.asked.size)

        // Also when the only one left: the fetch had begun, so the picture is kept for the next time.
        val other = camera.hold(file(2))
        val only = launch { cache.picture(file(2)) }
        runCurrent()
        only.cancel()
        other.complete(Unit)
        runCurrent()
        assertNotNull(cache.picture(file(2)))
        assertEquals(2, camera.asked.size)
    }

    @Test
    fun tilesGoBeforePicturesFetchedAheadAndScrolledAwayOnesAreNotFetched() = runTest {
        reset()
        val camera = Camera(TestRig(this))
        val cache = cache(camera)
        val gates = (1..3).map { camera.hold(file(it)) }
        repeat(3) { i -> launch { cache.picture(file(i + 1)) } }
        runCurrent()
        launch { cache.prefetch(file(10)) }
        val away = launch { cache.picture(file(4)) }
        launch { cache.picture(file(5)) }
        runCurrent()
        assertEquals((1..3).map { file(it).path }, camera.asked, "no more than three at once")
        away.cancel()
        runCurrent()
        gates.forEach { it.complete(Unit) }
        runCurrent()
        assertEquals(listOf(1, 2, 3, 5, 10).map { file(it).path }, camera.asked)
    }

    @Test
    fun noThumbnailIsRememberedForClosedClipsOnlyAndFailuresAreNot() = runTest {
        reset()
        val camera = Camera(TestRig(this)).apply { answer = { null } }
        val cache = cache(camera)
        repeat(2) { assertNull(cache.picture(file(1))) }
        assertEquals(1, camera.asked.size)
        repeat(2) { assertNull(cache.picture(file(2, growing = true))) }
        assertEquals(3, camera.asked.size)
        assertNull(cache(camera).picture(file(1)))
        assertEquals(4, camera.asked.size, "a new process asks again")

        camera.answer = { throw CameraApiException("timeout", "no answer") }
        assertNull(cache.picture(file(3)))
        assertFalse(cache.prefetch(file(3)))
        assertFailsWith<CameraApiException> { cache.jpeg(file(3)) }
        camera.answer = { throw IllegalStateException("anything") }
        assertNull(cache.picture(file(3)))
        camera.answer = { it.toByteArray() }
        assertNotNull(cache.picture(file(3)))
    }

    @Test
    fun aPictureThatCannotBeReadIsNotKept() = runTest {
        reset()
        val camera = Camera(TestRig(this))
        var broken = true
        val cache = cache(camera, decode = { if (broken) null else FakePicture(it) })
        assertNull(cache.picture(file(1)))
        broken = false
        assertNotNull(cache.picture(file(1)))
        assertEquals(2, camera.asked.size)
    }

    @Test
    fun aTileWaitsForTheCameraAndAsksAgainAfterAFailure() = runTest {
        reset()
        online = false
        val camera = Camera(TestRig(this))
        val cache = cache(camera)
        val tile = async { cache.await(file(1)) }
        advanceTimeBy(600_000)
        assertFalse(tile.isCompleted)
        assertEquals(emptyList(), camera.asked)
        camera.answer = { throw CameraApiException("timeout", "no answer") }
        online = true
        runCurrent()
        assertEquals(1, camera.asked.size)
        advanceTimeBy(ThumbnailCache.RETRY_MS)
        runCurrent()
        assertEquals(2, camera.asked.size)
        // Not over and over: the pauses grow.
        advanceTimeBy(ThumbnailCache.RETRY_MS * 2 - 1)
        assertEquals(2, camera.asked.size)
        // A new connection is asked at once.
        camera.answer = { it.toByteArray() }
        online = false
        runCurrent()
        online = true
        runCurrent()
        assertNotNull(tile.await())
        assertEquals(3, camera.asked.size)

        // A picture the camera does not have is not waited for.
        camera.answer = { null }
        assertNull(cache.await(file(2)))
        assertEquals(4, camera.asked.size)
    }

    @Test
    fun storageIsBoundedAndTheLongestUnusedGoFirst() = runTest {
        reset()
        val camera = Camera(TestRig(this)).apply { answer = { ByteArray(1_000) } }
        val cache = cache(camera, disk = 5_000)
        for (n in 1..5) cache.prefetch(file(n))
        assertNotNull(cache.jpeg(file(1))) // used again
        cache.prefetch(file(6))
        fun stored() = dir.walk().filter { it.isFile }.toList()
        assertEquals(5_000, stored().sumOf { it.length() })
        online = false
        assertNotNull(cache.jpeg(file(1)))
        assertNull(cache.jpeg(file(2)), "the one used longest ago went")

        // The order and the bound hold for a new process: 3 is the oldest now.
        online = true
        val later = cache(camera, disk = 5_000)
        later.prefetch(file(7))
        assertEquals(5, stored().size)
        online = false
        assertNull(later.jpeg(file(3)))
        assertNotNull(later.jpeg(file(1)))

        // Android may clear the cache folder under the app.
        dir.deleteRecursively()
        assertNull(later.jpeg(file(1)))
        online = true
        assertNotNull(later.picture(file(1)))
        assertEquals(1, stored().size)
    }

    @Test
    fun memoryIsBounded() = runTest {
        reset()
        val camera = Camera(TestRig(this))
        val one = 640L * 360 * 4
        val cache = cache(camera, memory = 2 * one)
        for (n in 1..2) cache.picture(file(n))
        cache.peek(file(1))
        cache.picture(file(3))
        assertNotNull(cache.peek(file(1)))
        assertNull(cache.peek(file(2)))
        assertNotNull(cache.peek(file(3)))
    }

    @Test
    fun forgettingEndsWhatIsOnItsWay() = runTest {
        reset()
        val camera = Camera(TestRig(this))
        val cache = cache(camera)
        cache.picture(file(1))
        val gates = (2..4).map { camera.hold(file(it)) }
        val waiting = (2..5).map { async { cache.picture(file(it)) } }
        runCurrent()
        cache.forget()
        // The same camera paired again before the old answers come.
        gates.forEach { it.complete(Unit) }
        runCurrent()
        assertTrue(waiting.all { it.isCompleted && it.await() == null })
        assertEquals(emptyList(), parent.walk().filter { it.isFile }.toList())
        assertNull(cache.peek(file(1)))
        assertNull(cache.peek(file(2)))
        assertNotNull(cache.picture(file(1)), "asked anew")
        assertEquals(1, camera.asked.count { it == file(2).path })
    }

    @Test
    fun aFileNameFromTheCameraNeverLeavesTheFolder() = runTest {
        reset()
        val cache = cache(Camera(TestRig(this)))
        val bad = file(1).copy(path = "../../../evil", name = "../../../evil")
        assertNotNull(cache.picture(bad))
        val stored = parent.walk().filter { it.isFile }.single()
        assertEquals(dir, stored.parentFile.parentFile)
        assertTrue(stored.name.all { it in "0123456789abcdef" })
    }
}
