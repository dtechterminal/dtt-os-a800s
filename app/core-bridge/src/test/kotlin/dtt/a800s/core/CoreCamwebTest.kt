package dtt.a800s.core

import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.FileSink
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.LiveFrame
import dtt.a800s.camera.Confirmation
import dtt.a800s.camera.PairingBundle
import dtt.a800s.camera.PairingPassword
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.TransferProgress
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.logic.Fmp4
import dtt.a800s.camera.logic.LanguagePack
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.testng.SkipException
import org.testng.annotations.AfterClass
import org.testng.annotations.BeforeClass
import org.testng.annotations.Test
import java.io.File
import java.io.RandomAccessFile
import java.net.HttpURLConnection
import java.net.ServerSocket
import java.net.URI
import java.nio.file.Files
import java.security.MessageDigest
import java.util.concurrent.TimeUnit
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import kotlin.random.Random
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.seconds

/**
 * Opt-in (group "camweb"): [CoreCameraRepository] on the host library against a real camweb in
 * mock mode (`camweb -mock`: ffmpeg-made SD card, fake RTSP with H.264 front and H.265 rear,
 * signed incident manifests, simulated updates). Pairs through the window like a phone, then
 * drives every call the app uses, ending with unpairing. Live view is checked down to the
 * decoder input: [Fmp4] turns camweb's fMP4 into Annex B, and ffmpeg must decode every frame.
 *
 *   ./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=<dir> -Pdtt.camweb.bin=<camweb>
 *
 * Methods run in priority order on one paired camera; unpairing is last.
 */
@Test(groups = ["camweb"])
class CoreCamwebTest {
    private lateinit var proc: Process
    private lateinit var dir: File
    private var port = 0
    private lateinit var repo: CoreCameraRepository
    private lateinit var bundle: PairingBundle

    @BeforeClass(groups = ["camweb"])
    fun start() {
        val bin = System.getProperty("dtt.camweb.bin") ?: throw SkipException("-Pdtt.camweb.bin not set")
        if (!tool("ffmpeg") || !tool("ffprobe")) throw SkipException("camweb's mock camera needs ffmpeg and ffprobe")
        dir = Files.createTempDirectory("dtt-camweb").toFile()
        port = ServerSocket(0).use { it.localPort }
        // A fresh SD card per run: the tests move, mark and delete clips.
        proc = ProcessBuilder(bin, "-mock", "-listen", "127.0.0.1:$port", "-data", File(dir, "data").path, "-mock-dir", File(dir, "sd").path)
            .redirectErrorStream(true).redirectOutput(File(dir, "camweb.log")).start()
        // camweb makes the mock SD card with ffmpeg first.
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(180)
        while (runCatching { http("GET", "/api/v1/hello") }.getOrNull()?.contains("\"api\":1") != true) {
            check(proc.isAlive) { "camweb exited: " + File(dir, "camweb.log").readText() }
            check(System.nanoTime() < deadline) { "camweb did not start" }
            Thread.sleep(200)
        }
        repo = CoreCameraRepository(ioTimeoutMs = 40_000, scratchDir = dir, verifyTimeoutMs = 30_000)
        pair()
    }

    private fun pair() {
        // The QR payload, as the app's scanner would read it from the camera display (UI-12).
        val qr = Regex("\"qr\":\"(DTT1:[^\"]+)\"").find(http("POST", "/api/v1/debug/pairing/open"))!!.groupValues[1]
        repo.bind(LinkBinding(0, "127.0.0.1", port))
        runBlocking {
            bundle = repo.pairFinish(repo.pairStart("Host test", PairingPassword.Qr(qr)))
            assertEquals(4, bundle.checkCode.length, "the check code both sides show")
            // Before the camera's button: 202 pending. Then the mock's stand-in for Approve.
            assertIs<Confirmation.Pending>(repo.pairConfirm(bundle))
            http("POST", "/api/v1/debug/pairing/approve")
            assertEquals(Confirmation.Approved, repo.pairConfirm(bundle))
            // Signed calls wait for the window to close (3 s after the confirm).
            withTimeout(15.seconds) { while (repo.hello().pairing.state != PairingWindowState.CLOSED) delay(250) }
        }
        repo.bind(LinkBinding(0, "127.0.0.1", port, bundle.credentials, bundle.deviceKey))
    }

    @AfterClass(alwaysRun = true, groups = ["camweb"])
    fun stop() {
        if (::repo.isInitialized) repo.bind(null)
        if (::proc.isInitialized) {
            proc.destroy()
            proc.waitFor(5, TimeUnit.SECONDS)
        }
        if (::dir.isInitialized) dir.deleteRecursively()
    }

    private fun tool(name: String) = runCatching { ProcessBuilder(name, "-version").start().waitFor() == 0 }.getOrDefault(false)

    /** Unsigned loopback request (hello and the mock's debug routes). */
    private fun http(method: String, path: String): String {
        val c = URI("http://127.0.0.1:$port$path").toURL().openConnection() as HttpURLConnection
        c.requestMethod = method
        c.setRequestProperty("X-Camweb", "1")
        c.connectTimeout = 1_000
        c.readTimeout = 5_000
        return c.inputStream.use { it.readBytes().decodeToString() }
    }

    private fun sha(f: File): String = MessageDigest.getInstance("SHA-256").digest(f.readBytes()).joinToString("") { "%02x".format(it) }

    private fun run(cmd: List<String>): Pair<Int, String> {
        val p = ProcessBuilder(cmd).redirectErrorStream(true).start()
        val out = p.inputStream.readBytes().decodeToString()
        return p.waitFor() to out
    }

    @Test(priority = 1)
    fun helloAfterPairingOffersTheWiredFeatures(): Unit = runBlocking {
        val f = repo.hello().features
        for (x in listOf(
            Feature.EVENTS, Feature.STILL, Feature.LIVE, Feature.FILES, Feature.GPS, Feature.THUMBS, Feature.MOMENTS, Feature.NOT_EVENT,
            Feature.INCIDENT, Feature.ACTIONS, Feature.UPDATE, Feature.CLIENTS, Feature.NETWORK,
        )) {
            assertTrue(x in f, "$x in $f")
        }
    }

    @Test(priority = 2)
    fun eventsSnapshotAndHistory(): Unit = runBlocking {
        val t0 = System.nanoTime()
        val first = withTimeout(10.seconds) { repo.events().first() }
        assertIs<CameraUpdate.State>(first)
        assertNotNull(first.state.recording)
        // first() cancels the collection: the blocked read is woken by disconnect(), not by the next heartbeat.
        assertTrue(System.nanoTime() - t0 < TimeUnit.SECONDS.toNanos(5), "events cancel promptly")
        val h = repo.eventHistory(limit = 50)
        assertTrue(h.size <= 50)
        assertTrue(h.zipWithNext().all { (a, b) -> (a.historyId ?: 0) < (b.historyId ?: 0) }, "oldest first")
    }

    /** Live view through [Fmp4] into Annex B, then decoded by ffmpeg: what MediaCodec gets on a phone. */
    private suspend fun liveDecodes(side: CameraSide, frames: Int, format: String) {
        val got = withTimeout(30.seconds) { repo.live(side).take(2 + frames).toList() }
        val meta = assertIs<LiveFrame.Meta>(got[0])
        assertEquals(format, meta.format)
        val track = Fmp4.parseInit(assertIs<LiveFrame.Init>(got[1]).bytes)
        assertEquals(format, track.format)
        assertEquals(meta.width to meta.height, track.width to track.height)
        val media = got.drop(2).map { assertIs<LiveFrame.Media>(it) }
        assertTrue(media.first().keyFrame, "the stream starts at a key frame")
        val t0 = System.nanoTime()
        val samples = media.flatMap { Fmp4.samples(it.bytes, track) }
        val demuxUs = (System.nanoTime() - t0) / 1_000.0 / media.size
        println("live ${side.wire} $format ${track.width}x${track.height}: demux to Annex B %.1f µs per fragment (avg of ${media.size}, host JVM)".format(demuxUs))
        assertEquals(frames, samples.size, "one access unit per fragment")
        assertTrue(samples.first().key)
        assertTrue(samples.zipWithNext().all { (a, b) -> b.timeUs > a.timeUs }, "times advance")
        val es = File(dir, "live-${side.wire}.$format")
        es.outputStream().use { o -> track.csd.forEach(o::write); samples.forEach { o.write(it.data) } }
        val (code, out) = run(listOf("ffprobe", "-v", "error", "-f", if (format == "h265") "hevc" else "h264", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=nb_read_frames,width,height", "-of", "csv=p=0", es.path))
        assertEquals(0, code, out)
        assertEquals("${track.width},${track.height},$frames", out.trim(), "ffmpeg decodes every frame of the demuxed stream")
    }

    @Test(priority = 3)
    fun liveFrontH264AndRearH265DecodeFromTheDemuxer(): Unit = runBlocking {
        liveDecodes(CameraSide.FRONT, 30, "h264")
        liveDecodes(CameraSide.REAR, 10, "h265")
    }

    @Test(priority = 4)
    fun liveViewerSlotsAreFreedWhenTheCollectorLeaves(): Unit = runBlocking {
        val a = launch(Dispatchers.Default) { repo.live(CameraSide.FRONT).collect {} }
        val b = launch(Dispatchers.Default) { repo.live(CameraSide.REAR).collect {} }
        delay(1_500)
        val third = assertFailsWith<CameraApiException> { repo.live(CameraSide.FRONT).first() }
        assertEquals(ErrorCodes.TOO_MANY_VIEWERS, third.code)
        val t0 = System.nanoTime()
        a.cancel()
        b.cancel()
        a.join()
        b.join()
        assertTrue(System.nanoTime() - t0 < TimeUnit.SECONDS.toNanos(1), "cancelling disconnects at once")
        withTimeout(10.seconds) {
            while (true) {
                val ok = runCatching { repo.live(CameraSide.FRONT).take(2).toList() }
                if (ok.isSuccess) break
                assertEquals(ErrorCodes.TOO_MANY_VIEWERS, (ok.exceptionOrNull() as CameraApiException).code)
                delay(200)
            }
        }
    }

    @Test(priority = 5)
    fun filesThumbnailsAndSummary(): Unit = runBlocking {
        val clips = repo.files(FileQuery(limit = 200)).items
        assertTrue(clips.isNotEmpty())
        val withThumb = clips.flatMap { it.files }.first { it.thumb }
        val jpeg = assertNotNull(repo.thumbnail(withThumb.path))
        assertEquals(0xFF, jpeg[0].toInt() and 0xff)
        assertEquals(0xD8, jpeg[1].toInt() and 0xff)
        assertNull(repo.thumbnail("Normal/Front/NO20000101-000000-000001F.mp4"), "no thumbnail is null, not an error")
        val sum = repo.filesSummary()
        assertTrue(sum.any { it.count > 0 } && sum.all { it.count >= 0 && it.bytes >= 0 }, sum.toString())
    }

    @Test(priority = 6)
    fun downloadsResumeWithIfRangeAndRecogniseCompleteFiles(): Unit = runBlocking {
        val f = repo.files(FileQuery(category = ClipCategory.NORMAL, limit = 200)).items.flatMap { it.files }
            .filter { !it.growing && it.kind == FileKind.VIDEO }.minBy { it.sizeBytes }
        val out = File(dir, f.name)
        val sink = FileSink(out)
        val full = repo.download(f.path, sink).toList()
        val done = full.last()
        assertTrue(done.done)
        assertEquals(f.sizeBytes, out.length())
        assertEquals(f.sizeBytes, done.bytes)
        val etag = assertNotNull(ResumeTags.read(out), "the ETag of the first report is kept next to the file")
        assertEquals(etag, done.etag)
        val whole = sha(out)

        // A partial file resumes from where it stopped (Range + If-Range against the stored ETag).
        RandomAccessFile(out, "rw").use { it.setLength(f.sizeBytes / 2) }
        val resumed = repo.download(f.path, sink, resumeFrom = out.length()).toList()
        assertTrue(resumed.first().bytes >= f.sizeBytes / 2, "resumed, not restarted: ${resumed.first()}")
        assertEquals(whole, sha(out))

        // A complete file is recognised without a transfer.
        val again = repo.download(f.path, sink, resumeFrom = out.length()).toList()
        assertEquals(f.sizeBytes, again.last().bytes)
        assertEquals(whole, sha(out))

        // Without a stored ETag there is nothing safe to resume against: start over. (Ten bytes
        // that are not the file's: a resume would splice them in and the hash would differ.)
        out.writeBytes(ByteArray(10) { 0x55 })
        ResumeTags.write(out, null)
        repo.download(f.path, sink, resumeFrom = 10).toList()
        assertEquals(whole, sha(out))

        // Cancelling keeps the partial bytes and the tag; the next call completes the file.
        out.delete()
        ResumeTags.write(out, null)
        val firstReport: TransferProgress = repo.download(f.path, sink).first()
        assertNotNull(firstReport.etag)
        assertEquals(firstReport.etag, ResumeTags.read(out))
        repo.download(f.path, sink, resumeFrom = out.length()).toList()
        assertEquals(whole, sha(out))

        // A non-file sink is staged and copied.
        val mem = java.io.ByteArrayOutputStream()
        repo.download(f.path, { mem }).toList()
        assertEquals(f.sizeBytes, mem.size().toLong())
    }

    @Test(priority = 7)
    fun aClipWithoutFragmentsHasNoIndex(): Unit = runBlocking {
        assertTrue(Feature.CLIP_INDEX in repo.hello().features)
        // The mock's own clips are plain MP4s, as the stock recorder's: 422, so they are fetched whole.
        val f = repo.files(FileQuery(limit = 200)).items.flatMap { it.files }.first { it.kind == FileKind.VIDEO && !it.growing }
        assertNull(repo.clipIndex(f.path))
        val e = assertFailsWith<CameraApiException> { repo.clipIndex("Normal/Front/NO20200101-000000-000001F.mp4") }
        assertEquals(ErrorCodes.NOT_FOUND to 404, e.code to e.httpStatus)
    }

    @Test(priority = 7)
    fun gpsLogsBecomeTracks(): Unit = runBlocking {
        val logs = repo.gpsLogs()
        assertTrue(logs.isNotEmpty())
        val points = repo.gpsTrack(logs.first().name)
        assertTrue(points.isNotEmpty())
        assertTrue(points.all { it.lat in -90.0..90.0 && it.lon in -180.0..180.0 })
    }

    @Test(priority = 8)
    fun incidentPackIsVerifiedThenStored(): Unit = runBlocking {
        val ev = repo.files(FileQuery(category = ClipCategory.EVENT, limit = 200)).items.first { it.hashed }
        val zip = File(dir, "incident.zip")
        val pack = repo.buildIncidentPack(listOf(ev.id), FileSink(zip))
        assertTrue(pack.allVerified, pack.verifications.toString())
        assertEquals(zip.length(), pack.sizeBytes)
        ZipFile(zip).use { z ->
            val entries = z.entries().toList()
            assertTrue(entries.all { it.method == ZipEntry.STORED })
            for (f in ev.files) {
                val packed = z.getEntry(f.name)
                assertEquals(f.sizeBytes, packed.size)
                assertNotNull(z.getEntry("${f.name}.manifest.json"))
                assertEquals(64, z.getEntry("${f.name}.manifest.sig").size)
            }
            assertTrue("\"camera_id\":\"" in z.getInputStream(z.getEntry("incident.json")).readBytes().decodeToString())
        }

        // With the wrong device key, verification fails and nothing is written.
        val wrong = CoreCameraRepository(scratchDir = dir).also { it.bind(LinkBinding(0, "127.0.0.1", port, bundle.credentials, ByteArray(32) { 9 })) }
        val bad = File(dir, "bad.zip")
        val r = wrong.buildIncidentPack(listOf(ev.id), FileSink(bad))
        wrong.bind(null)
        assertTrue(!r.allVerified && r.verifications.none { it.signatureValid })
        assertEquals(0, r.sizeBytes)
        assertTrue(!bad.exists(), "an unverified pack is never written")

        val notHashed = repo.files(FileQuery(category = ClipCategory.NORMAL)).items.first()
        assertEquals(ErrorCodes.NOT_HASHED, assertFailsWith<CameraApiException> { repo.buildIncidentPack(listOf(notHashed.id), FileSink(bad)) }.code)
    }

    // After the update test: a marked moment makes `install` answer `busy` while its clip is written.
    @Test(priority = 10)
    fun momentsNotAnEventDeleteAndActions(): Unit = runBlocking {
        assertTrue(repo.markMoment().momentId > 0)
        val ev = repo.files(FileQuery(category = ClipCategory.EVENT, limit = 200)).items.first { it.type == "EV" }
        val moved = repo.notAnEvent(listOf(ev.id))
        assertEquals(1, moved.moved.size + moved.failed.size)
        val del = repo.delete(paths = listOf("Normal/Front/NO20000101-000000-000001F.mp4"))
        assertTrue("Normal/Front/NO20000101-000000-000001F.mp4" in del.failed, del.toString())
        assertEquals(null, repo.action(CameraAction.PHOTO).rotated)
        repo.action(CameraAction.RECORD_STOP)
        repo.action(CameraAction.RECORD_START)
    }

    @Test(priority = 8)
    fun phoneTimeWithAFractionIsAccepted(): Unit = runBlocking {
        // Instant.now() carries nanoseconds; the API takes whole seconds (API.md §1).
        val now = java.time.Instant.now().plusNanos(123_456_789)
        val t = repo.setTime(now, 19_800, "in")
        assertNotNull(t)
        val dev = repo.events().first().state.device
        assertNotNull(dev)
        assertEquals(19_800, dev.utcOffsetS)
        assertEquals("IN", dev.country)
        assertTrue(dev.timeValid)
    }

    @Test(priority = 9)
    fun updateUploadResumesVerifiesAndInstalls(): Unit = runBlocking {
        assertTrue(repo.updateStatus().state != UpdateState.UNKNOWN)
        val bytes = Random(1).nextBytes(9 * 1024 * 1024 + 123)
        val sha = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
        val pkg = UpdatePackage("0.3.0", sha, bytes.size.toLong(), 3, "test", true, "camera") { bytes.inputStream() }
        val progress = repo.uploadUpdate(pkg).toList()
        assertTrue(progress.last().done)
        val st = repo.updateStatus()
        assertEquals(UpdateState.VERIFIED, st.state)
        assertEquals(sha, st.stagedSha256)
        repo.installUpdate(sha)

        val failing = "dtt-mock-fail:bad_signature".toByteArray() + ByteArray(1000)
        val fsha = MessageDigest.getInstance("SHA-256").digest(failing).joinToString("") { "%02x".format(it) }
        withTimeout(30.seconds) {
            // The install walks installing → restarting → idle; a new upload waits for that.
            while (repo.updateStatus().state != UpdateState.IDLE) delay(250)
        }
        val e = assertFailsWith<CameraApiException> {
            repo.uploadUpdate(UpdatePackage("0.3.1", fsha, failing.size.toLong(), 4, "test", true, "camera") { failing.inputStream() }).toList()
        }
        assertEquals("bad_signature", e.code)
    }

    @Test(priority = 11)
    fun pairedPhonesListAndPassphraseRotation(): Unit = runBlocking {
        val me = repo.clients().single { it.current }
        assertEquals("Host test", me.name)
        assertEquals(bundle.credentials.kid, me.kid)
        assertEquals("not_found", assertFailsWith<CameraApiException> { repo.revokeClient("0000000000000000") }.code)
        val p = repo.rotateHotspotPassphrase()
        assertTrue(p.length in 8..63 && p != bundle.passphrase, "a new WPA passphrase")
    }

    /** A valid `DTTVOX01` pack: every clip the camera requires, each a short 16 kHz IMA ADPCM WAV. */
    private fun voicePack(language: String, label: String, required: List<String>): ByteArray {
        fun le16(v: Int) = byteArrayOf(v.toByte(), (v shr 8).toByte())
        fun le32(v: Int) = byteArrayOf(v.toByte(), (v shr 8).toByte(), (v shr 16).toByte(), (v shr 24).toByte())
        val data = ByteArray(256) { 0x11 }
        val clip = "RIFF".toByteArray() + le32(4 + 28 + 12 + 8 + data.size) + "WAVEfmt ".toByteArray() + le32(20) +
            le16(0x11) + le16(1) + le32(16_000) + le32(8110) + le16(256) + le16(4) + le16(2) + le16(505) +
            "fact".toByteArray() + le32(4) + le32(400) + "data".toByteArray() + le32(data.size) + data
        val sha = MessageDigest.getInstance("SHA-256").digest(clip).joinToString("") { "%02x".format(it) }
        val entries = required.joinToString(",") { """{"id":"$it","len":${clip.size},"sha256":"$sha","samples":400}""" }
        val header = """{"v":1,"language":"$language","label":"$label","source":"host-test","clips":[$entries]}""".toByteArray()
        return required.fold("DTTVOX01".toByteArray() + le32(header.size) + header) { acc, _ -> acc + clip }
    }

    @Test(priority = 12)
    fun voicePackReplacesTheBuiltInEnglishAndComesBack(): Unit = runBlocking {
        val start = repo.voice()
        assertTrue(start.active.builtin, "mock camera starts on the built-in voice")
        assertEquals("en", start.builtin.language)
        val pack = voicePack("hi", "हिन्दी · Test", start.required)
        val id = MessageDigest.getInstance("SHA-256").digest(pack).joinToString("") { "%02x".format(it) }
        val installed = repo.installVoice(pack)
        assertEquals(id, installed.active.id)
        assertEquals("हिन्दी · Test", installed.active.label)
        assertEquals(id, repo.installVoice(pack).active.id, "the active pack again is a no-op")
        val broken = pack.copyOf().also { it[it.size - 1] = (it[it.size - 1] + 1).toByte() }
        val e = assertFailsWith<CameraApiException> { repo.installVoice(broken) }
        assertEquals(ErrorCodes.BAD_VOICE_PACK, e.code)
        assertEquals(id, repo.voice().active.id, "a refused pack leaves the voice as it was")
        assertTrue(repo.resetVoice().active.builtin)
    }

    @Test(priority = 13)
    fun theScreensLanguageNeedsItsPack(): Unit = runBlocking {
        assertTrue(Feature.SCREEN_LANGUAGE in repo.hello().features)
        assertNull(repo.screenLanguage().language)
        val russian = mapOf("language" to "ru")
        assertEquals(ErrorCodes.LANGUAGE_PACK_MISSING, assertFailsWith<CameraApiException> { repo.updateSettings(russian) }.code)
        val pack = File("../../shell/packs/ru.dttlang").readBytes()
        val ref = assertNotNull(LanguagePack.read(pack))
        assertEquals(ref.language to ref.id, repo.setScreenLanguage(pack).let { it.language to it.id })
        repo.updateSettings(russian)
        assertEquals("ru", repo.settings().values["language"])
        val broken = pack.copyOf().also { it[it.size - 1] = (it[it.size - 1] + 1).toByte() }
        val e = assertFailsWith<CameraApiException> { repo.setScreenLanguage(broken) }
        assertEquals("bad_language_pack: language pack refused: checksum", e.message)
        assertEquals(ref.id, repo.screenLanguage().id, "a refused pack leaves the one before")
        repo.updateSettings(mapOf("language" to "en"))
    }

    @Test(priority = 14)
    fun aMapGoesToTheCameraAndARoutePlannedOnThePhoneIsTaken(): Unit = runBlocking {
        assertTrue(Feature.NAV in repo.hello().features)
        // The made-up test town of dtt-nav (`dtt-navpack fixture`), in Iceland's empty middle.
        val town = File(dir, "town.dttmap")
        javaClass.getResourceAsStream("/town.dttmap")!!.use { input -> town.outputStream().use { input.copyTo(it) } }
        CoreMapPacks().use { packs ->
            val info = assertNotNull(packs.info(town))
            assertEquals("Testby", info.name)
            assertEquals(town.length(), info.bytes)
            assertNull(packs.info(File(dir, "camweb.log")), "a log is no map")
            assertTrue(packs.search(town, "a street", null).any { it.name.startsWith("A Street") })

            val empty = repo.navStatus()
            assertEquals(emptyList(), empty.packs)
            assertNull(empty.route)
            assertTrue(empty.roomFor(info.id, info.bytes))

            // West edge to the east side of the town.
            val plan = assertIs<dtt.a800s.camera.nav.MapPlan.Found>(packs.plan(town, 64.8017986 to -18.4989439, null, 64.8054679 to -18.4577565, avoidTolls = false))
            val route = plan.route
            assertEquals(info.id, route.pack)
            assertTrue(route.meters > 1500 && route.seconds > 60 && route.line.size >= 2 && route.steps.isNotEmpty(), "${route.meters} m, ${route.seconds} s")
            // Off until the owner switches it on.
            assertEquals(false, empty.guidanceOn)
            assertEquals(ErrorCodes.GUIDANCE_OFF, assertFailsWith<CameraApiException> { repo.navSetRoute(route.bytes) }.code)
            repo.updateSettings(mapOf(dtt.a800s.camera.nav.NavStatus.SETTING to "ON"))
            assertEquals(true, repo.navStatus().guidanceOn)
            // Without the map the camera does not take the route.
            assertEquals(ErrorCodes.PACK_MISSING, assertFailsWith<CameraApiException> { repo.navSetRoute(route.bytes) }.code)

            var sent: dtt.a800s.camera.nav.NavSent? = null
            val progress = repo.navSendPack(town) { sent = it }.toList()
            assertTrue(progress.last().done)
            assertEquals(dtt.a800s.camera.nav.NavSent(info.id, true, null), sent)
            val held = repo.navStatus()
            assertEquals(listOf(info.id to "Testby"), held.packs.map { it.id to it.name })
            assertEquals(info.bytes, held.usedBytes)

            val driving = repo.navSetRoute(route.bytes)
            assertEquals(info.id, driving.route?.pack)
            assertEquals(route.seconds, driving.route?.seconds)
            // A route with a byte changed is refused, and the one before stays.
            val bad = route.bytes.copyOf().also { it[it.size / 2] = (it[it.size / 2] + 1).toByte() }
            assertEquals(ErrorCodes.BAD_ROUTE, assertFailsWith<CameraApiException> { repo.navSetRoute(bad) }.code)
            assertNotNull(repo.navStatus().route)
            assertNull(repo.navClearRoute().route)

            assertEquals(emptyList(), repo.navRemovePack(info.id).packs)
        }
    }

    @Test(priority = 100)
    fun unpairRevokesTheKeyAndEndsTheEventsStream(): Unit = runBlocking {
        val events = async(Dispatchers.Default, start = CoroutineStart.UNDISPATCHED) {
            runCatching { repo.events().collect {} }.exceptionOrNull()
        }
        delay(1_000)
        repo.unpair()
        val ended = withTimeout(10.seconds) { events.await() }
        assertEquals(ErrorCodes.REVOKED, assertIs<CameraApiException>(ended).code, "4002 ends the stream instead of reconnecting")
        assertEquals(ErrorCodes.AUTH_REQUIRED, assertFailsWith<CameraApiException> { repo.status() }.code, "core forgot the key")
        val stale = CoreCameraRepository().also { it.bind(LinkBinding(0, "127.0.0.1", port, bundle.credentials)) }
        val refused = assertFailsWith<CameraApiException> { stale.status() }
        stale.bind(null)
        assertEquals(401, refused.httpStatus, refused.code)
        // Unpairing again is not an error for the camera; this client has no key left to send.
        assertEquals(ErrorCodes.AUTH_REQUIRED, assertFailsWith<CameraApiException> { repo.unpair() }.code)
    }

    /** The answer arrives, says what happened to the Wi-Fi password, and then the key is void. */
    @Test(priority = 101)
    fun factoryResetSaysThatThePasswordChangedAndRevokesThisPhone(): Unit = runBlocking {
        pair()
        val before = bundle.passphrase
        val events = async(Dispatchers.Default, start = CoroutineStart.UNDISPATCHED) {
            runCatching { repo.events().collect {} }.exceptionOrNull()
        }
        delay(1_000)
        assertEquals(true, repo.action(CameraAction.FACTORY_RESET).rotated)
        val ended = withTimeout(10.seconds) { events.await() }
        assertEquals(ErrorCodes.REVOKED, assertIs<CameraApiException>(ended).code)
        assertFailsWith<CameraApiException> { repo.status() }
        // Pairing again works, with the new password.
        pair()
        assertTrue(bundle.passphrase != before, "a new Wi-Fi password")
        assertNotNull(repo.status().recording)
    }
}
