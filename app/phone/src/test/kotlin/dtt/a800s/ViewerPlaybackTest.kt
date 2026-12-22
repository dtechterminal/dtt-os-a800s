package dtt.a800s

import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.library.LibraryFilter
import dtt.a800s.ui.library.LibraryViewModel
import dtt.a800s.ui.library.PlayCache
import dtt.a800s.ui.library.ViewerViewModel
import dtt.a800s.ui.perf.InMemoryPerfStore
import dtt.a800s.ui.perf.PerfResultViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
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
        override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> {
            paths += path
            return inner.download(path, sink, resumeFrom)
        }
    }

    private class Env(val rig: TestRig, val repo: Counting, val cache: PlayCache, val dir: File)

    private suspend fun TestScope.connected(sampleClip: Boolean = true): Env {
        val main = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(main)
        val rig = TestRig(this, sampleClip = if (sampleClip) ({ sample }) else null)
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
        val env = connected()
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
    fun aClipDamagedOnTheCardIsSaidAndItsCopyDropped() = runTest {
        // gap-live-chain-3: the index error ended the app, and the .part file stayed, so every
        // later Play of the clip ended it again.
        fun box(type: String, body: ByteArray) =
            java.nio.ByteBuffer.allocate(8 + body.size).putInt(8 + body.size).put(type.toByteArray(Charsets.ISO_8859_1)).put(body).array()
        val init = sample.copyOf(Fmp4Index.index(File.createTempFile("sample", ".mp4").apply { writeBytes(sample); deleteOnExit() }).initSize.toInt())
        // A moof that ends in a tfdt with nothing in it, as a bad block can leave it.
        val traf = box("traf", box("tfhd", byteArrayOf(0, 2, 0, 0, 0, 0, 0, 1)) + box("tfdt", ByteArray(0)))
        val damaged = init + box("moof", traf) + box("mdat", ByteArray(100))
        val env = connected()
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
