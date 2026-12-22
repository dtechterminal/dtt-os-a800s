package dtt.a800s

import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ClipIndex
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.library.ClipStream
import dtt.a800s.ui.library.LibraryFilter
import dtt.a800s.ui.library.LibraryViewModel
import dtt.a800s.ui.library.PlayCache
import dtt.a800s.ui.library.ViewerViewModel
import dtt.a800s.ui.perf.InMemoryPerfStore
import dtt.a800s.ui.perf.PerfResultViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * The owner's flows "open a clip and watch it" and "open a Performance run's clip", end to end on
 * the simulated camera: Library lists the clip, the Viewer fetches the front low-res copy into the
 * phone's cache, makes it seekable and hands the player a file; a Performance result opens its clip
 * at the run. The simulated camera sends a real fragmented MP4 here (the app's simulated asset,
 * ffmpeg-made), so [Fmp4Index] runs on a real file; the host test (core-bridge `CoreRecorderdTest`)
 * does the same against camweb serving a card recorderd wrote.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class ViewerPlaybackTest {

    private val sample = File("src/simulated/assets/fake/clip.mp4").readBytes()

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    /** Counts downloads by path. */
    private class Counting(val inner: CameraRepository) : CameraRepository by inner {
        val paths = mutableListOf<String>()
        val ranges = mutableListOf<Pair<Long, Long?>>()
        var etag: String? = null
        override suspend fun clipIndex(path: String): ClipIndex? = inner.clipIndex(path)?.let { it.copy(etag = etag ?: it.etag) }
        override fun downloadRange(path: String, file: File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> {
            ranges += start to end
            return inner.downloadRange(path, file, start, end, etag.takeIf { this.etag == null })
        }
        override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> {
            paths += path
            return inner.download(path, sink, resumeFrom)
        }
    }

    private class Env(val rig: TestRig, val repo: Counting, val cache: PlayCache, val dir: File)

    /** [clipIndex]: whether the camera tells where a clip's fragments lie, so that it plays while it downloads. */
    private suspend fun TestScope.connected(sampleClip: Boolean = true, clipIndex: Boolean = true): Env {
        val main = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(main)
        val rig = TestRig(this, sampleClip = if (sampleClip) ({ sample }) else null)
        if (!clipIndex) rig.fake.features -= Feature.CLIP_INDEX
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        val repo = Counting(rig.fake)
        val dir = Files.createTempDirectory("play").toFile()
        return Env(rig, repo, PlayCache(repo, { dir }, io = main), dir)
    }

    @Test
    fun aLibraryClipPlaysFromTheFrontLowResCopy() = runTest {
        // A camera without the index: every file is fetched whole.
        val env = connected(clipIndex = false)
        val lib = LibraryViewModel(null, env.repo, env.rig.manager, null, null, io = StandardTestDispatcher(testScheduler))
        advanceTimeBy(2_000)
        val clip = lib.ui.value.groups.flatMap { it.clips }.first { it.category == ClipCategory.NORMAL && it.files.any { f -> f.camera == CameraSide.REAR } }
        val vm = ViewerViewModel(clip.id, env.repo, env.rig.manager, null, player = env.cache)
        advanceTimeBy(1_000)
        assertEquals(clip.id, vm.ui.value.clip?.id)
        assertEquals(listOf(CameraSide.FRONT, CameraSide.REAR), vm.ui.value.playable)
        assertNull(vm.ui.value.playback, "nothing plays before Play")

        vm.play()
        advanceTimeBy(5_000)
        val pb = assertNotNull(vm.ui.value.playback)
        assertNull(pb.error)
        assertEquals(CameraSide.FRONT, pb.side)
        assertTrue(pb.lowRes, "the front low-res copy, not the 4K file")
        val file = assertNotNull(pb.file)
        assertEquals(clip.files.first { it.camera == CameraSide.FRONT }.lowResPath, env.repo.paths.single())
        assertEquals(0L, pb.startMs)
        // The phone's copy is seekable: a sidx before the first fragment, every byte of the clip kept.
        val ix = Fmp4Index.index(file)
        assertTrue(ix.hadSidx)
        assertEquals(6.0, ix.durationS, 0.1)
        // Every fragment of the camera's file, unchanged (ffmpeg's trailing mfra is dropped: the sidx replaces it).
        val src = Fmp4Index.index(File.createTempFile("sample", ".mp4").apply { writeBytes(sample); deleteOnExit() })
        assertEquals(src.fragments.map { it.size }, ix.fragments.map { it.size })
        assertEquals(12, ix.fragments.size)
        assertTrue(env.dir.listFiles()!!.none { it.name.endsWith(".part") })

        // Play again (or come back later): from the phone's copy, nothing fetched.
        vm.stopPlayback()
        assertNull(vm.ui.value.playback)
        vm.play()
        advanceTimeBy(500)
        assertEquals(file, vm.ui.value.playback?.file)
        assertEquals(1, env.repo.paths.size)

        // The rear plays its own file.
        vm.play(CameraSide.REAR)
        advanceTimeBy(5_000)
        assertEquals(CameraSide.REAR, vm.ui.value.playback?.side)
        assertNotNull(vm.ui.value.playback?.file)
        assertEquals(clip.files.first { it.camera == CameraSide.REAR }.path, env.repo.paths.last())

        // Full quality, from the preview: the camera's own file, from the same place.
        vm.play(CameraSide.FRONT, fullQuality = true, fromMs = 2_500)
        advanceTimeBy(5_000)
        val full = assertNotNull(vm.ui.value.playback)
        assertFalse(full.lowRes)
        assertEquals(2_500L, full.startMs)
        assertNotNull(full.file)
        assertEquals(clip.files.first { it.camera == CameraSide.FRONT }.path, env.repo.paths.last())

        // A player error on the phone's copy shows in words and drops the file.
        vm.stopPlayback("This clip can't be played on the phone (ERROR_CODE_DECODING_FAILED)")
        assertNull(vm.ui.value.playback?.file)
        assertEquals("This clip can't be played on the phone (ERROR_CODE_DECODING_FAILED)", vm.ui.value.playback?.error)
        env.dir.deleteRecursively()
    }

    @Test
    fun fullQualityTakesThePreviewsPlaceWhileItDownloads() = runTest {
        val env = connected()
        val clip = env.rig.fake.files(FileQuery(limit = 200)).items.first { it.category == ClipCategory.NORMAL && it.files.none { f -> f.growing } }
        val front = clip.files.first { it.camera == CameraSide.FRONT }
        val vm = ViewerViewModel(clip.id, env.repo, env.rig.manager, null, player = env.cache)
        advanceTimeBy(1_000)
        vm.play()
        advanceTimeBy(2_000)
        val preview = assertNotNull(vm.ui.value.playback?.file)

        vm.play(fullQuality = true, fromMs = 2_500)
        runCurrent()
        val meanwhile = assertNotNull(vm.ui.value.playback)
        assertEquals(preview, meanwhile.file, "the preview plays on")
        assertTrue(meanwhile.upgrading && meanwhile.lowRes)
        advanceTimeBy(5_000)
        val full = assertNotNull(vm.ui.value.playback)
        assertFalse(full.lowRes || full.upgrading)
        assertEquals(2_500L, full.startMs)
        assertEquals(1f, full.fraction)
        assertEquals(listOf(0f..1f), full.downloaded)
        assertNull(full.note)
        val stream = assertNotNull(full.stream)

        // The player's file is the one the app used to write; the copy is the camera's, under its usual name.
        val src = File.createTempFile("sample", ".mp4").apply { writeBytes(sample); deleteOnExit() }
        val seekable = File(env.dir.parentFile, "${env.dir.name}-seekable.mp4").also { Fmp4Index.seekable(src, it); it.deleteOnExit() }
        assertContentEquals(seekable.readBytes(), read(stream))
        val copy = File(env.dir, front.name.substringBeforeLast('.') + ".mp4")
        assertContentEquals(sample.copyOf(stream.layout.end.toInt()), copy.readBytes())
        assertEquals(setOf(preview.name, copy.name), env.dir.list()!!.toSet())

        // Again: from the copy.
        val asked = env.repo.ranges.size
        vm.stopPlayback()
        vm.play(fullQuality = true)
        advanceTimeBy(100)
        assertContentEquals(seekable.readBytes(), read(assertNotNull(vm.ui.value.playback?.stream)))
        assertEquals(asked, env.repo.ranges.size)
        env.dir.deleteRecursively()
    }

    private suspend fun closedClip(env: Env, category: ClipCategory = ClipCategory.NORMAL) =
        env.rig.fake.files(FileQuery(limit = 200)).items.first { it.category == category && it.files.none { f -> f.growing } }

    @Test
    fun fullQualityStartsWhereThePreviewIsByThen() = runTest {
        val env = connected()
        val vm = ViewerViewModel(closedClip(env).id, env.repo, env.rig.manager, null, player = env.cache)
        advanceTimeBy(1_000)
        vm.play()
        advanceTimeBy(2_000)
        assertNotNull(vm.ui.value.playback?.file)
        vm.play(fullQuality = true, fromMs = 500)
        // The user moves the preview while the full quality is on its way.
        vm.playerAt(4_000)
        advanceTimeBy(3_000)
        val full = assertNotNull(vm.ui.value.playback)
        assertNotNull(full.stream)
        assertEquals(4_000L, full.startMs)

        // A preview that has come to its end: from where the full quality was asked for.
        vm.stopPlayback()
        vm.play()
        advanceTimeBy(2_000)
        vm.play(fullQuality = true, fromMs = 500)
        vm.playerAt(5_900)
        advanceTimeBy(3_000)
        assertNotNull(vm.ui.value.playback?.stream)
        assertEquals(500L, vm.ui.value.playback?.startMs)
        env.dir.deleteRecursively()
    }

    @Test
    fun aClipTheCameraHasClosedSinceTheListingPlaysWhileItDownloads() = runTest {
        val env = connected()
        val src = assertNotNull(ClipPlayback.source(closedClip(env), CameraSide.FRONT, fullQuality = true))
        suspend fun play() = mutableListOf<PlayCache.Step>().also { l -> env.cache.prepare(src, growing = true).collect { l += it } }
        assertIs<PlayCache.Step.Streaming>(play().single())
        assertTrue(env.repo.paths.isEmpty())
        assertTrue(File(env.dir, src.cacheName).isFile)
        // Again: from that copy.
        val asked = env.repo.ranges.size
        assertIs<PlayCache.Step.Streaming>(play().single())
        assertEquals(asked, env.repo.ranges.size)

        // The other way round: listed as closed, and the camera still writes to it.
        File(env.dir, src.cacheName).delete()
        val open = object : CameraRepository by env.repo {
            override suspend fun clipIndex(path: String) = env.repo.clipIndex(path)?.copy(etag = null)
        }
        PlayCache(open, { env.dir }, io = StandardTestDispatcher(testScheduler)).prepare(src, growing = false).collect {}
        assertEquals(listOf("live-${src.cacheName}"), env.dir.list()!!.toList(), "not kept as the whole clip")
        env.dir.deleteRecursively()
    }

    @Test
    fun aClipUnlockedWhileItStreamsComesAsAWhole() = runTest {
        val env = connected()
        val clip = env.rig.fake.files(FileQuery(limit = 200)).items.first { it.type == "EV" && it.files.none { f -> f.growing } }
        // The link drops after the first piece, so that the rest needs another request.
        var down = true
        val repo = object : CameraRepository by env.repo {
            override fun downloadRange(path: String, file: File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> = flow {
                env.repo.downloadRange(path, file, start, end, etag).collect {
                    emit(it)
                    delay(1)
                    if (down) throw CameraApiException(ErrorCodes.NOT_CONNECTED, "gone")
                }
            }
        }
        val vm = ViewerViewModel(clip.id, repo, env.rig.manager, null, player = PlayCache(repo, { env.dir }, io = StandardTestDispatcher(testScheduler)))
        advanceTimeBy(500)
        vm.play(fullQuality = true)
        advanceTimeBy(100)
        assertEquals(1, env.repo.ranges.size)
        vm.notAnEvent()
        down = false
        advanceTimeBy(5_000)
        val pb = assertNotNull(vm.ui.value.playback)
        assertNull(pb.error ?: pb.note)
        assertEquals(1f, pb.fraction)
        assertEquals("NO", vm.ui.value.clip?.type)
        val now = assertNotNull(ClipPlayback.source(vm.ui.value.clip!!, CameraSide.FRONT, fullQuality = true))
        assertTrue(env.repo.ranges.size > 1)
        assertTrue(File(env.dir, now.cacheName).isFile, env.dir.list()!!.toList().toString())
        env.dir.deleteRecursively()
    }

    @Test
    fun notesOfACopyThatIsGoneAreNotBelieved() = runTest {
        val env = connected()
        val src = assertNotNull(ClipPlayback.source(closedClip(env), CameraSide.FRONT, fullQuality = true))
        suspend fun play(startMs: Long, forMs: Long): List<String> {
            val job = launch { PlayCache(env.repo, { env.dir }, io = StandardTestDispatcher(testScheduler)).prepare(src, growing = false, { startMs }).collect {} }
            advanceTimeBy(forMs)
            // As the system ends the app: what is in the folder now is what stays.
            val left = env.dir.list()!!.toList()
            job.cancelAndJoin()
            return left
        }
        play(0, 5)
        val notes = env.dir.list()!!.single { it.endsWith(".ranges") }
        assertTrue(File(env.dir, src.cacheName + ".stream").delete())
        assertFalse(notes in play(4_000, 5))
        env.dir.deleteRecursively()
    }

    private fun read(s: ClipStream): ByteArray = s.open(0).use { r ->
        val out = java.io.ByteArrayOutputStream()
        val buffer = ByteArray(5_000)
        while (true) out.write(buffer, 0, r.read(buffer, 0, buffer.size).takeIf { it > 0 } ?: break)
        out.toByteArray()
    }

    @Test
    fun aStoppedDownloadGoesOnWhereItWasUnlessTheFileChanged() = runTest {
        val env = connected()
        val clip = env.rig.fake.files(FileQuery(limit = 200)).items.first { it.category == ClipCategory.NORMAL && it.files.none { f -> f.growing } }
        val src = assertNotNull(ClipPlayback.source(clip, CameraSide.FRONT, fullQuality = true))
        suspend fun play(cache: PlayCache, forMs: Long) {
            val job = launch { cache.prepare(src, growing = false).collect {} }
            advanceTimeBy(forMs)
            job.cancelAndJoin()
        }
        // The simulated camera sends 64 KB, then waits 15 ms: one piece has come.
        play(env.cache, 5)
        assertEquals(listOf(0L), env.repo.ranges.map { it.first })
        assertTrue(File(env.dir, src.cacheName + ".stream").isFile)
        // A new process.
        fun again() = PlayCache(env.repo, { env.dir }, io = StandardTestDispatcher(testScheduler))
        play(again(), 5)
        assertEquals(64L * 1024, env.repo.ranges.last().first, "only what was missing")
        assertTrue(File(env.dir, src.cacheName).isFile)

        File(env.dir, src.cacheName).delete()
        play(env.cache, 5)
        env.repo.etag = "\"another file\""
        play(again(), 1_000)
        assertEquals(0L, env.repo.ranges.last().first, "from the start")
        assertContentEquals(sample.copyOf(File(env.dir, src.cacheName).length().toInt()), File(env.dir, src.cacheName).readBytes())
        env.dir.deleteRecursively()
    }

    @Test
    fun aLostLinkIsSaidAndTheClipGoesOnWhenItIsBack() = runTest {
        val env = connected()
        var down = false
        val repo = object : CameraRepository by env.repo {
            override fun downloadRange(path: String, file: File, start: Long, end: Long?, etag: String?): Flow<TransferProgress> = flow {
                env.rig.fake.downloadRange(path, file, start, end, etag).collect {
                    emit(it)
                    delay(1)
                    if (down) throw CameraApiException(ErrorCodes.NOT_CONNECTED, "gone")
                }
            }
        }
        val clip = env.rig.fake.files(FileQuery(limit = 200)).items.first { it.category == ClipCategory.NORMAL && it.files.any { f -> f.camera == CameraSide.REAR } && it.files.none { f -> f.growing } }
        val vm = ViewerViewModel(clip.id, repo, env.rig.manager, null, player = PlayCache(repo, { env.dir }, io = StandardTestDispatcher(testScheduler)))
        advanceTimeBy(1_000)
        down = true
        vm.play(CameraSide.REAR)
        advanceTimeBy(500)
        val cut = assertNotNull(vm.ui.value.playback)
        assertNotNull(cut.stream, "the first seconds play")
        assertTrue(cut.fraction!! < 1f)
        assertTrue(cut.note!!.startsWith("No link to the camera"), cut.note)
        assertNull(cut.error)
        vm.playerWaiting(true)
        assertTrue(vm.ui.value.playback!!.stalled)
        down = false
        advanceTimeBy(3_000)
        assertNull(vm.ui.value.playback?.note)
        assertEquals(1f, vm.ui.value.playback?.fraction)
        env.dir.deleteRecursively()
    }

    @Test
    fun aClipDamagedOnTheCardIsSaidAndItsCopyDropped() = runTest {
        // gap-live-chain-3: the index error ended the app, and the .part file stayed, so every
        // later Play of the clip ended it again.
        fun box(type: String, body: ByteArray) =
            java.nio.ByteBuffer.allocate(8 + body.size).putInt(8 + body.size).put(type.toByteArray(Charsets.ISO_8859_1)).put(body).array()
        val init = sample.copyOf(Fmp4Index.index(File.createTempFile("sample", ".mp4").apply { writeBytes(sample); deleteOnExit() }).initSize.toInt())
        // A moof that ends in a tfdt with nothing in it, as a bad block can leave it.
        val traf = box("traf", box("tfhd", byteArrayOf(0, 2, 0, 0, 0, 0, 0, 1)) + box("tfdt", ByteArray(0)))
        val damaged = init + box("moof", traf) + box("mdat", ByteArray(100))
        val env = connected(clipIndex = false)
        val repo = object : CameraRepository by env.rig.fake {
            override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> = flow {
                sink.open(append = false).use { it.write(damaged) }
                emit(TransferProgress(damaged.size.toLong(), damaged.size.toLong(), done = true))
            }
        }
        val cache = PlayCache(repo, { env.dir }, io = StandardTestDispatcher(testScheduler))
        val src = ClipPlayback.Source(CameraSide.FRONT, "Normal/Front/x.mp4", "x.mp4", lowRes = false)
        assertFailsWith<PlayCache.NotPlayable> { cache.prepare(src, growing = false).collect {} }
        assertTrue(env.dir.listFiles()!!.none { it.name.endsWith(".part") })
        env.dir.deleteRecursively()
    }

    @Test
    fun aPerformanceResultOpensItsClipPlayingAtTheRun() = runTest {
        val env = connected()
        val result = env.rig.fake.performanceResults(50, null).items.first { it.clips.isNotEmpty() }
        val detail = PerfResultViewModel(result.id, env.repo, env.rig.manager, InMemoryPerfStore(), Files.createTempDirectory("perf").toFile())
        advanceTimeBy(500)
        val range = assertNotNull(detail.ui.value.detail).result.clips.first()
        // The result's clip is in the Library listing (the Viewer finds it by id).
        val listed = env.rig.fake.files(FileQuery(limit = 200)).items.map { it.id }
        assertTrue(range.clipId in listed, "${range.clipId} listed")

        // The result screen's row opens the Viewer with the clip and clip_from_s (AppNav Routes.Viewer(id, atS)).
        val vm = ViewerViewModel(range.clipId, env.repo, env.rig.manager, null, player = env.cache, atS = 2.5)
        advanceTimeBy(5_000)
        val pb = assertNotNull(vm.ui.value.playback, "plays at once, without a tap")
        assertNotNull(pb.file)
        assertEquals(CameraSide.FRONT, pb.side)
        assertEquals(2_500L, pb.startMs)

        // A start past what the phone's copy holds plays from the start.
        val far = ViewerViewModel(range.clipId, env.repo, env.rig.manager, null, player = env.cache, atS = 40.0)
        advanceTimeBy(5_000)
        assertEquals(0L, far.ui.value.playback?.startMs)
        env.dir.deleteRecursively()
    }

    @Test
    fun aFileThatIsNotAClipSaysSo() = runTest {
        // Without the sample the simulated camera sends filler bytes, as a broken file would be.
        val env = connected(sampleClip = false)
        val clip = env.rig.fake.files(FileQuery(limit = 200)).items.first { it.category == ClipCategory.NORMAL && it.files.none { f -> f.growing } }
        val vm = ViewerViewModel(clip.id, env.repo, env.rig.manager, null, player = env.cache)
        advanceTimeBy(1_000)
        vm.play()
        advanceTimeBy(10_000)
        val pb = assertNotNull(vm.ui.value.playback)
        assertNull(pb.file)
        assertTrue(pb.error!!.startsWith("This clip can't be played on the phone"), pb.error)
        assertTrue(env.dir.listFiles()!!.none { it.name.endsWith(".mp4") }, "no broken copy kept")
        env.dir.deleteRecursively()
    }

    @Test
    fun theLibraryListsNormalEventAndParkingClipsWithTheirLowResCopies() = runTest {
        val env = connected()
        val lib = LibraryViewModel(null, env.repo, env.rig.manager, null, null, io = StandardTestDispatcher(testScheduler))
        advanceTimeBy(2_000)
        val all = lib.ui.value.groups.flatMap { it.clips }
        assertTrue(all.any { it.category == ClipCategory.NORMAL })
        assertTrue(all.any { it.category == ClipCategory.EVENT })
        assertTrue(all.filter { it.category != ClipCategory.PHOTO }.all { c -> c.files.first { it.camera == CameraSide.FRONT }.lowResPath != null })
        lib.setFilter(LibraryFilter.EVENTS)
        advanceTimeBy(100)
        assertTrue(lib.ui.value.groups.flatMap { it.clips }.all { it.category == ClipCategory.EVENT || it.category == ClipCategory.PARKING })
    }
}
