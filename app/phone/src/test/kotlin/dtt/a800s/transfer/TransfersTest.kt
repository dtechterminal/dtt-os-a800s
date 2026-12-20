package dtt.a800s.transfer

import dtt.a800s.T0
import dtt.a800s.TestRig
import dtt.a800s.ZONE
import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.TransferProgress
import dtt.a800s.connection.Want
import dtt.a800s.ui.common.SavedFiles
import dtt.a800s.ui.library.ViewerViewModel
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.nio.file.Files
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Clip downloads: gallery rows (A26), pending-row clean-up, the path by Android version, resume. */
@OptIn(ExperimentalCoroutinesApi::class)
class TransfersTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    // ---- MediaStore values ----

    @Test
    fun aClipGoesToMoviesAsAPendingVideoWithItsRecordingTime() {
        val at = T0.plusSeconds(42)
        val item = GalleryItem.of("NO20261219-120833-082750F.mp4", FileKind.VIDEO, at, "DTT")
        assertEquals(GalleryCollection.VIDEO, item.collection)
        // The real column names, so a constant mix-up would show.
        assertEquals(
            mapOf(
                "_display_name" to "NO20261219-120833-082750F.mp4",
                "mime_type" to "video/mp4",
                "relative_path" to "Movies/DTT",
                "datetaken" to at.toEpochMilli(),
                "is_pending" to 1,
            ),
            item.pendingValues(),
        )
        assertEquals(mapOf("is_pending" to 0), GalleryItem.publishValues())
    }

    @Test
    fun aPhotoGoesToPictures() {
        val ph = GalleryItem.of("PH20261219-120833-000001F.jpg", FileKind.PHOTO, null, "DTT")
        assertEquals(GalleryCollection.IMAGE, ph.collection)
        assertEquals("Pictures/DTT", ph.relativePath)
        assertEquals("image/jpeg", ph.mime)
        assertFalse("datetaken" in ph.pendingValues(), "no time, no DATE_TAKEN")
        // A photo by kind with an odd name is still an image; a .ts clip keeps its own type.
        assertEquals(GalleryCollection.IMAGE, GalleryItem.of("PH0001", FileKind.PHOTO, null, "DTT").collection)
        assertEquals("image/jpeg", GalleryItem.of("PH0001", FileKind.PHOTO, null, "DTT").mime)
        assertEquals("video/mp2t", GalleryItem.of("NO1.ts", FileKind.VIDEO, null, "DTT").mime)
    }

    /** Records what the saver asks of MediaStore. */
    private class FakeRows(val failUpdate: Boolean = false) : MediaRows<String> {
        val log = mutableListOf<String>()
        val inserted = mutableMapOf<String, Map<String, Any>>()
        val written = mutableMapOf<String, ByteArrayOutputStream>()
        override fun insert(collection: GalleryCollection, values: Map<String, Any>): String {
            val row = "content://media/${collection.name.lowercase()}/${inserted.size + 1}"
            inserted[row] = values
            log += "insert $row pending=${values["is_pending"]}"
            return row
        }
        override fun output(row: String): OutputStream = ByteArrayOutputStream().also { written[row] = it }
        override fun update(row: String, values: Map<String, Any>) {
            log += "update $row pending=${values["is_pending"]}"
            if (failUpdate) throw IOException("update refused")
        }
        override fun delete(row: String) {
            log += "delete $row"
            inserted.remove(row)
        }
    }

    private val clipItem = GalleryItem.of("NO1.mp4", FileKind.VIDEO, T0, "DTT")

    @Test
    fun aSavedItemIsWrittenThenPublished() = runTest {
        val rows = FakeRows()
        val row = GallerySaver(rows).save(clipItem) { it.write(byteArrayOf(1, 2, 3)) }
        assertEquals(listOf("insert $row pending=1", "update $row pending=0"), rows.log)
        assertEquals(3, rows.written.getValue(row).size())
    }

    @Test
    fun aFailedWriteDeletesThePendingRow() = runTest {
        val rows = FakeRows()
        assertFailsWith<IOException> { GallerySaver(rows).save(clipItem) { throw IOException("disk full") } }
        assertEquals(listOf("insert content://media/video/1 pending=1", "delete content://media/video/1"), rows.log)
        assertTrue(rows.inserted.isEmpty())
    }

    @Test
    fun aFailedPublishDeletesThePendingRow() = runTest {
        val rows = FakeRows(failUpdate = true)
        assertFailsWith<IOException> { GallerySaver(rows).save(clipItem) { it.write(1) } }
        assertEquals("delete content://media/video/1", rows.log.last())
    }

    @Test
    fun aCancelledSaveDeletesThePendingRow() = runTest {
        val rows = FakeRows()
        val writing = CompletableDeferred<Unit>()
        val job = launch {
            GallerySaver(rows).save(clipItem) {
                writing.complete(Unit)
                CompletableDeferred<Unit>().await() // never finishes: cancelled mid-write
            }
        }
        writing.await()
        job.cancelAndJoin()
        assertEquals(listOf("insert content://media/video/1 pending=1", "delete content://media/video/1"), rows.log)
    }

    // ---- The path by Android version ----

    @Test
    fun androidFourteenAndLaterSaveInTheBackgroundService() {
        for (sdk in 29..33) assertEquals(TransferPath.IN_APP, TransferPolicy.path(sdk, thenShare = false), "API $sdk keeps the in-app path")
        for (sdk in 34..37) assertEquals(TransferPath.BACKGROUND_SERVICE, TransferPolicy.path(sdk, thenShare = false), "API $sdk")
        // Share needs the app on screen when the download ends.
        assertEquals(TransferPath.IN_APP, TransferPolicy.path(37, thenShare = true))
        // No service (tests, the live package): in the app.
        assertEquals(TransferPath.IN_APP, TransferPolicy.path(37, thenShare = false, serviceAvailable = false))
    }

    @Test
    fun aRefusedServiceStartLeavesNothingQueued() {
        val runner = ClipTransferRunner(NoRepo, { null }, null, "DTT")
        val refused = ClipTransfers(runner, 34) { false }
        val r = refused.newRequest(listOf(item("a.mp4")), Destination.PHONE)
        assertFalse(refused.startInBackground(r))
        assertNull(refused.next())

        val started = mutableListOf<Unit>()
        val ok = ClipTransfers(runner, 34) { started += Unit; true }
        val r2 = ok.newRequest(listOf(item("b.mp4")), Destination.GALLERY)
        assertTrue(ok.startInBackground(r2))
        assertEquals(1, started.size)
        assertEquals(r2, ok.next())
        assertNull(ok.next())

        assertFalse(ClipTransfers(runner, 37, startService = null).startInBackground(r2), "no service, no background")
        assertEquals(TransferPath.IN_APP, ClipTransfers(runner, 37, startService = null).path(false))
    }

    // ---- The runner against the simulated camera ----

    private fun item(name: String, size: Long = 1000) = TransferItem("/$name", name, size, FileKind.VIDEO, CameraSide.FRONT, T0)

    /** A repository for code paths that must not call it. */
    private val NoRepo: CameraRepository = java.lang.reflect.Proxy.newProxyInstance(
        CameraRepository::class.java.classLoader, arrayOf(CameraRepository::class.java),
    ) { _, m, _ -> error("unexpected call: ${m.name}") } as CameraRepository

    private suspend fun TestScope.connected(): Pair<TestRig, Clip> {
        val rig = TestRig(this).also { it.pairDirectly() }
        rig.manager.want(Want.UI)
        advanceTimeBy(1_000)
        val clip = rig.fake.files(FileQuery(limit = 50)).items.first { it.category == ClipCategory.NORMAL && it.files.none { f -> f.growing } }
        return rig to clip
    }

    private fun tempDir(): File = Files.createTempDirectory("dtt-transfer").toFile().apply { deleteOnExit() }

    @Test
    fun savingToThePhoneKeepsTheFilesInTheAppFolder() = runTest {
        val (rig, clip) = connected()
        val dir = tempDir()
        val runner = ClipTransferRunner(rig.fake, { dir }, null, "DTT")
        val out = runner.run(TransferRequest(1, TransferItem.of(clip, ZONE), Destination.PHONE)).toList()
        val done = assertIs<TransferStatus.Done>(out.last())
        assertEquals(clip.files.map { it.name }, done.saved.map { it.name })
        done.saved.forEach { assertTrue(it.file!!.length() > 0) }
        val running = out.filterIsInstance<TransferStatus.Running>()
        assertTrue(running.zipWithNext().all { (a, b) -> b.fraction >= a.fraction }, "progress never goes back")
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun savingToTheGalleryExportsWithTheClipTimeAndDropsTheAppCopy() = runTest {
        val (rig, clip) = connected()
        val dir = tempDir()
        val exported = mutableListOf<Pair<GalleryItem, Long>>()
        val gallery = GalleryExport { f, g -> exported += g to f.length(); "content://media/external_primary/video/media/${exported.size}" }
        val runner = ClipTransferRunner(rig.fake, { dir }, gallery, "DTT")
        val out = runner.run(TransferRequest(2, TransferItem.of(clip, ZONE, CameraSide.FRONT), Destination.GALLERY)).toList()
        val done = assertIs<TransferStatus.Done>(out.last())
        assertEquals(1, exported.size)
        val (g, bytes) = exported.single()
        assertEquals("Movies/DTT", g.relativePath)
        assertEquals(clip.localTime.atZone(ZONE).toInstant().toEpochMilli(), g.dateTakenMs)
        assertTrue(bytes > 0)
        assertNull(done.saved.single().file)
        assertEquals("content://media/external_primary/video/media/1", done.saved.single().galleryUri)
        assertTrue(dir.listFiles().orEmpty().isEmpty(), "no second copy left in the app folder")
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun aGalleryFailureIsReportedNotThrown() = runTest {
        val (rig, clip) = connected()
        val runner = ClipTransferRunner(rig.fake, { tempDir() }, { _, _ -> throw IOException("MediaStore refused") }, "DTT")
        val out = runner.run(TransferRequest(3, TransferItem.of(clip, ZONE, CameraSide.FRONT), Destination.GALLERY)).toList()
        assertEquals(TransferStatus.Failed(3, "io_error"), out.last())
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    /** Sends [first] bytes then drops the link once; records where each attempt resumed. */
    private inner class Flaky(private val code: String, private val first: Int = 1000) : CameraRepository by NoRepo {
        val resumes = mutableListOf<Long>()
        override fun download(path: String, sink: ByteSink, resumeFrom: Long): Flow<TransferProgress> = flow {
            resumes += resumeFrom
            sink.open(append = resumeFrom > 0).use { it.write(ByteArray(if (resumes.size == 1) first else 500)) }
            if (resumes.size == 1) throw CameraApiException(code, "link lost")
            emit(TransferProgress(resumeFrom + 500, 1500, done = true))
        }
    }

    @Test
    fun aDroppedLinkResumesFromTheBytesOnThePhone() = runTest {
        val repo = Flaky("not_connected")
        val dir = tempDir()
        var waits = 0
        val runner = ClipTransferRunner(repo, { dir }, null, "DTT", linkReady = { waits++; true })
        val out = runner.run(TransferRequest(4, listOf(item("NO1.mp4", 1500)), Destination.PHONE)).toList()
        assertEquals(listOf(0L, 1000L), repo.resumes, "Range resume from the partial file")
        assertTrue(out.any { it is TransferStatus.Running && it.waitingForLink })
        assertIs<TransferStatus.Done>(out.last())
        assertEquals(1500, File(dir, "NO1.mp4").length())
        assertEquals(2, waits)
    }

    @Test
    fun aFinalAnswerIsNotRetried() = runTest {
        val repo = Flaky("not_found")
        val runner = ClipTransferRunner(repo, { tempDir() }, null, "DTT")
        assertEquals(TransferStatus.Failed(5, "not_found"), runner.run(TransferRequest(5, listOf(item("x.mp4")), Destination.PHONE)).toList().last())
        assertEquals(1, repo.resumes.size)
    }

    @Test
    fun noLinkNoDownload() = runTest {
        val repo = Flaky("not_connected")
        val runner = ClipTransferRunner(repo, { tempDir() }, null, "DTT", linkReady = { false })
        assertEquals(TransferStatus.Failed(6, "not_connected"), runner.run(TransferRequest(6, listOf(item("x.mp4")), Destination.PHONE)).toList().last())
        assertTrue(repo.resumes.isEmpty())
    }

    // ---- The viewer, by Android version ----

    @Test
    fun theViewerSavesInTheAppBeforeAndroidFourteen() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val (rig, clip) = connected()
        val dir = tempDir()
        var serviceStarts = 0
        val transfers = ClipTransfers(ClipTransferRunner(rig.fake, { dir }, null, "DTT"), 33) { serviceStarts++; true }
        val vm = ViewerViewModel(clip.id, rig.fake, rig.manager, null, transfers = transfers)
        advanceTimeBy(2_000)
        vm.save(CameraSide.FRONT)
        advanceTimeBy(5_000)
        assertEquals(0, serviceStarts)
        assertEquals("Saved to the phone", vm.ui.value.message)
        assertNull(vm.ui.value.busy)
        assertTrue(File(dir, clip.files.first { it.camera == CameraSide.FRONT }.name).length() > 0)
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    @Test
    fun theViewerHandsTheSaveToTheServiceOnAndroidFourteen() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val (rig, clip) = connected()
        val dir = tempDir()
        var serviceStarts = 0
        val transfers = ClipTransfers(ClipTransferRunner(rig.fake, { dir }, null, "DTT"), 34) { serviceStarts++; true }
        val vm = ViewerViewModel(clip.id, rig.fake, rig.manager, null, transfers = transfers)
        advanceTimeBy(2_000)
        vm.save(null, destination = Destination.GALLERY)
        runCurrent()
        assertEquals(1, serviceStarts)
        assertEquals(TransferWords.IN_BACKGROUND, vm.ui.value.message)
        val queued = transfers.next()!!
        assertEquals(Destination.GALLERY, queued.destination)
        assertEquals(clip.files.size, queued.items.size)
        // What the service reports reaches the screen while it is open.
        transfers.report(TransferStatus.Running(queued.id, 0, 2, "x", CameraSide.FRONT, 0.25f))
        runCurrent()
        assertEquals(0.25f, vm.ui.value.progress)
        transfers.report(TransferStatus.Done(queued.id, Destination.GALLERY, emptyList()))
        runCurrent()
        assertEquals("Saved to the gallery", vm.ui.value.message)
        assertNull(vm.ui.value.busy)
        // Share still downloads in the app: it opens the share sheet at the end.
        vm.save(null, thenShare = true)
        runCurrent()
        assertEquals(1, serviceStarts)
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    // ---- Words and the share sheet ----

    @Test
    fun notificationWords() {
        val r = TransferStatus.Running(1, 1, 3, "NO2.mp4", CameraSide.REAR, 0.5f)
        assertEquals("Saving to the gallery", TransferWords.progressTitle(Destination.GALLERY))
        assertEquals("2 of 3 · Rear", TransferWords.progressText(r))
        assertEquals("Paused while the camera records", TransferWords.progressText(r.copy(throttled = true)))
        assertEquals("Waiting for the camera to come back", TransferWords.progressText(r.copy(waitingForLink = true)))
        assertEquals("Saved 1 file to the gallery", TransferWords.done(TransferStatus.Done(1, Destination.GALLERY, listOf(SavedItem("a", null, "u")))))
    }

    @Test
    fun theShareTypeFollowsTheFiles() {
        assertEquals("video/mp4", SavedFiles.shareMime(listOf("a.mp4", "b.MP4"), "video/mp4"))
        assertEquals("image/jpeg", SavedFiles.shareMime(listOf("p.jpg"), "video/mp4"), "a photo is not shared as video/mp4")
        assertEquals("video/*", SavedFiles.shareMime(listOf("a.mp4", "b.ts"), "video/mp4"))
        assertEquals("*/*", SavedFiles.shareMime(listOf("a.mp4", "p.jpg"), "video/mp4"))
        assertEquals("application/zip", SavedFiles.shareMime(listOf("incident-1.zip"), "application/zip"))
    }

    /**
     * Android 18 readiness: every ACTION_SEND the app builds grants read access explicitly, with
     * the URIs in ClipData, instead of relying on Android to copy EXTRA_STREAM into a grant.
     */
    @Test
    fun everyShareGrantsReadAccessExplicitly() {
        val root = File("src/main")
        assertTrue(root.isDirectory, "run from the phone module: ${File(".").absolutePath}")
        val senders = root.walkTopDown().filter { it.isFile && it.extension == "kt" }
            .filter { SEND.containsMatchIn(it.readText()) }.toList()
        assertTrue(senders.isNotEmpty())
        for (f in senders) {
            val text = f.readText()
            assertTrue("FLAG_GRANT_READ_URI_PERMISSION" in text, "${f.path} sends without a read grant")
            assertTrue("clipData" in text || "setClipData" in text, "${f.path} sends without ClipData")
        }
    }

    private companion object {
        val SEND = Regex("""Intent\.ACTION_SEND(_MULTIPLE)?\b""")
    }
}
