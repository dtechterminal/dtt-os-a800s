package dtt.a800s.core

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.CameraUpdate
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.Confirmation
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.FileSink
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.PairingBundle
import dtt.a800s.camera.PairingPassword
import dtt.a800s.camera.PairingWindowState
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.logic.ClipLayout
import dtt.a800s.camera.logic.ClipPlayback
import dtt.a800s.camera.logic.Fmp4Index
import dtt.a800s.camera.logic.KnownSettings
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.TestSetup
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.testng.SkipException
import org.testng.annotations.AfterClass
import org.testng.annotations.BeforeClass
import org.testng.annotations.Test
import java.io.File
import java.net.HttpURLConnection
import java.net.ServerSocket
import java.net.URI
import java.net.UnixDomainSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.SocketChannel
import java.nio.file.Files
import java.util.Collections
import java.util.concurrent.TimeUnit
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.seconds

/**
 * Opt-in (group "camweb", needs `-Pdtt.recorderd.bin` too): the owner's Library and Performance
 * flows through the app's [CoreCameraRepository] against camweb serving a card that **recorderd**
 * wrote, in its real layout and names (recorderd/README.md "Clips and power safety": fragmented
 * MP4, `.s_Front` low-res copies, `.t_` thumbnails, impacts as `Event/EV…`), not the cardv-layout
 * card of `camweb -mock`:
 *
 * 1. `recorderd sim` records 130 s on 18 Dec (an impact at 30 s), as fast as it can;
 * 2. a second `recorderd sim --speed 1 --start-utc now` keeps recording on the same card in real
 *    time, as on the camera while the phone is connected;
 * 3. `camweb -mock -mock-dir <card>` serves that card (the `.camweb-mock` marker stops it adding
 *    its own clips) with its simulated perfd (a scripted drive under a real GPS mux).
 *
 * Then, as the app does it: the listing and thumbnails; the Viewer's play path (front low-res
 * copy and rear file fetched, made seekable by [Fmp4Index], checked with ffprobe and an ffmpeg
 * seek); the camera's index of a clip and the clip fetched in parts; Performance armed with the live stream open (state changes and samples as they happen,
 * the result event), the result's clips found in the listing and played, again from a fresh
 * connection ("after a reconnect").
 *
 *   ./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=<dir> -Pdtt.camweb.bin=<camweb> -Pdtt.recorderd.bin=<recorderd>
 */
@Test(groups = ["camweb"])
class CoreRecorderdTest {
    private lateinit var dir: File
    private lateinit var sd: File
    private var camweb: Process? = null
    private var recorder: Process? = null
    private var port = 0
    private lateinit var repo: CoreCameraRepository
    private lateinit var bundle: PairingBundle

    private fun tool(name: String) = runCatching { ProcessBuilder(name, "-version").start().waitFor() == 0 }.getOrDefault(false)

    @BeforeClass(groups = ["camweb"])
    fun start() {
        val camwebBin = System.getProperty("dtt.camweb.bin") ?: throw SkipException("-Pdtt.camweb.bin not set")
        val recorderdBin = System.getProperty("dtt.recorderd.bin") ?: throw SkipException("-Pdtt.recorderd.bin not set")
        if (!tool("ffmpeg") || !tool("ffprobe")) throw SkipException("recorderd's simulation needs ffmpeg and ffprobe")
        // Short paths: camweb's simulated perfd puts Unix sockets in its data directory, and a
        // socket path is at most 104 bytes on macOS (the JVM's temp dir there is ~50 already).
        val tmp = File("/tmp").takeIf { it.isDirectory && it.canWrite() }
        dir = (if (tmp != null) Files.createTempDirectory(tmp.toPath(), "dtt-rd") else Files.createTempDirectory("dtt-rd")).toFile()
        sd = File(dir, "sd")
        val data = File(dir, "recorderd-data")
        // 1. Yesterday's drive, recorded at full speed: Normal sets, and the impact's Event set.
        val old = ProcessBuilder(recorderdBin, "sim", "--sd", sd.path, "--data", data.path, "--seconds", "130", "--impact", "30:3.0")
            .redirectErrorStream(true).redirectOutput(File(dir, "recorderd-old.log")).start()
        check(old.waitFor(240, TimeUnit.SECONDS)) { "recorderd sim did not finish" }
        check(old.exitValue() == 0) { "recorderd sim: " + File(dir, "recorderd-old.log").readText().takeLast(2000) }
        // 2. Recording now, in real time, while the phone is connected.
        recorder = ProcessBuilder(recorderdBin, "sim", "--sd", sd.path, "--data", data.path, "--seconds", "900", "--speed", "1", "--start-utc", "now",
            "--socket", File(dir, "rd.sock").path)
            .redirectErrorStream(true).redirectOutput(File(dir, "recorderd-live.log")).start()
        // 3. camweb on that card, with its simulated perfd.
        File(sd, ".camweb-mock").writeText("recorderd card\n")
        port = ServerSocket(0).use { it.localPort }
        camweb = ProcessBuilder(camwebBin, "-mock", "-listen", "127.0.0.1:$port", "-data", File(dir, "cw").path, "-mock-dir", sd.path)
            .redirectErrorStream(true).redirectOutput(File(dir, "camweb.log")).start()
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(60)
        while (runCatching { http("GET", "/api/v1/hello") }.getOrNull()?.contains("\"api\":1") != true) {
            check(camweb!!.isAlive) { "camweb exited: " + File(dir, "camweb.log").readText() }
            check(System.nanoTime() < deadline) { "camweb did not start" }
            Thread.sleep(200)
        }
        val qr = Regex("\"qr\":\"(DTT1:[^\"]+)\"").find(http("POST", "/api/v1/debug/pairing/open"))!!.groupValues[1]
        repo = CoreCameraRepository(ioTimeoutMs = 40_000, scratchDir = dir, verifyTimeoutMs = 30_000)
        repo.bind(LinkBinding(0, "127.0.0.1", port))
        runBlocking {
            bundle = repo.pairFinish(repo.pairStart("Host test", PairingPassword.Qr(qr)))
            repo.pairConfirm(bundle)
            http("POST", "/api/v1/debug/pairing/approve")
            assertEquals(Confirmation.Approved, repo.pairConfirm(bundle))
            withTimeout(15.seconds) { while (repo.hello().pairing.state != PairingWindowState.CLOSED) delay(250) }
        }
        repo.bind(LinkBinding(0, "127.0.0.1", port, bundle.credentials, bundle.deviceKey))
    }

    @AfterClass(alwaysRun = true, groups = ["camweb"])
    fun stop() {
        if (::repo.isInitialized) repo.bind(null)
        for (p in listOfNotNull(camweb, recorder)) {
            p.destroy()
            if (!p.waitFor(5, TimeUnit.SECONDS)) p.destroyForcibly()
        }
        if (::dir.isInitialized) dir.deleteRecursively()
    }

    private fun http(method: String, path: String): String {
        val c = URI("http://127.0.0.1:$port$path").toURL().openConnection() as HttpURLConnection
        c.requestMethod = method
        c.setRequestProperty("X-Camweb", "1")
        c.connectTimeout = 1_000
        c.readTimeout = 5_000
        return c.inputStream.use { it.readBytes().decodeToString() }
    }

    private fun run(vararg cmd: String): Pair<Int, String> {
        val p = ProcessBuilder(*cmd).redirectErrorStream(true).start()
        val out = p.inputStream.readBytes().decodeToString()
        return p.waitFor() to out
    }

    private suspend fun listing(): List<Clip> {
        val all = mutableListOf<Clip>()
        var cursor: String? = null
        do {
            val page = repo.files(FileQuery(limit = 200, cursor = cursor))
            all += page.items
            cursor = page.nextCursor
        } while (cursor != null)
        return all
    }

    /** Video frames ffmpeg decodes from [f], and its length as ffprobe reads it. */
    private fun probe(f: File): Pair<Int, Double> {
        val (code, out) = run("ffprobe", "-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=nb_read_frames:format=duration", "-of", "default=nw=1", f.path)
        assertEquals(0, code, out)
        val frames = Regex("nb_read_frames=(\\d+)").find(out)!!.groupValues[1].toInt()
        val duration = Regex("duration=([0-9.]+)").find(out)?.groupValues?.get(1)?.toDouble() ?: 0.0
        return frames to duration
    }

    /**
     * The Viewer's play path for [path]: fetched to the phone, made seekable, then checked: the copy
     * decodes as many frames as the camera's file, ffprobe reads its length from the index, and
     * ffmpeg seeks into it. Returns the index.
     */
    private suspend fun playable(path: String): Fmp4Index.Index {
        val got = File(dir, "dl-" + path.replace('/', '_'))
        got.delete()
        val last = repo.download(path, FileSink(got)).toList().last()
        assertTrue(last.done, "$path downloaded")
        val play = File(dir, "play-" + got.name)
        val ix = Fmp4Index.seekable(got, play)
        assertTrue(ix.fragments.isNotEmpty(), "$path has fragments")
        assertTrue(ix.references.all { it.fragments.first().keyTicks != null } || ix.references.first().fragments.first().keyTicks == null, "seek points at key frames")
        val (srcFrames, _) = probe(got)
        val (frames, duration) = probe(play)
        assertEquals(srcFrames, frames, "$path: the phone's copy decodes every frame")
        assertEquals(ix.durationS, duration, 0.6, "$path: the length comes from the index")
        if (ix.durationS > 4) {
            val at = "%.1f".format(java.util.Locale.ROOT, ix.durationS / 2)
            val (code, out) = run("ffmpeg", "-v", "error", "-ss", at, "-i", play.path, "-frames:v", "1", "-f", "null", "-")
            assertEquals(0, code, "seek to $at s in $path: $out")
        }
        return ix
    }

    @Test(priority = 1)
    fun theLibraryListsRecorderdClipsWithThumbnailsAndLowResCopies(): Unit = runBlocking {
        var clips = listing()
        val normal = clips.filter { it.category == ClipCategory.NORMAL && it.localTime.year == 2026 && it.localTime.dayOfMonth == 18 }
        val event = clips.filter { it.category == ClipCategory.EVENT && it.localTime.dayOfMonth == 18 }
        assertTrue(normal.isNotEmpty(), "Normal clips from the 18th: ${clips.map { it.id }}")
        assertTrue(event.isNotEmpty(), "the impact's Event clip: ${clips.map { it.id }}")
        for (c in normal + event) {
            val front = c.files.first { it.camera == CameraSide.FRONT }
            val rear = c.files.first { it.camera == CameraSide.REAR }
            assertEquals(FileKind.VIDEO, front.kind)
            assertEquals("${c.category.wire}/.s_Front/${front.name}", front.lowResPath, "recorderd's low-res copy")
            assertTrue(front.thumb && rear.thumb, "${c.id}: thumbnails")
            val jpeg = assertNotNull(repo.thumbnail(front.path))
            assertEquals(0xFFD8, ((jpeg[0].toInt() and 0xff) shl 8) or (jpeg[1].toInt() and 0xff))
        }
        assertEquals("gsensor", event.first().reason)
        assertTrue(event.first().protected)
        // Lengths of fragmented clips: camweb reads them after a listing asked (and not from a file
        // written in the last 10 s), and a later listing has them.
        withTimeoutOrNull(30.seconds) { while (clips.first { it.id == normal.last().id }.durationS == null) { delay(500); clips = listing() } }
        val closed = clips.first { it.id == normal.last().id }
        assertEquals(60.0, assertNotNull(closed.durationS, "duration_s of a closed recorderd clip"), 1.0)
        // The clip being recorded now is listed too.
        assertTrue(clips.any { it.localTime.year >= 2026 && it.localTime.dayOfMonth != 18 }, "today's clip: ${clips.map { it.id }}")
    }

    @Test(priority = 2)
    fun normalAndEventClipsPlayFromTheirSeekableCopies(): Unit = runBlocking {
        val clips = listing().filter { it.localTime.dayOfMonth == 18 }
        for (c in listOf(clips.first { it.category == ClipCategory.NORMAL }, clips.first { it.category == ClipCategory.EVENT })) {
            val front = assertNotNull(ClipPlayback.source(c, CameraSide.FRONT))
            assertTrue(front.lowRes)
            val ix = playable(front.path)
            assertEquals(c.durationS ?: ix.durationS, ix.durationS, 1.0)
            val rear = assertNotNull(ClipPlayback.source(c, CameraSide.REAR))
            playable(rear.path)
            // Save fetches the camera's own (full-quality) front file; it plays too.
            playable(assertNotNull(ClipPlayback.source(c, CameraSide.FRONT, fullQuality = true)).path)
        }
    }

    /**
     * "Play full quality": the camera's index says what [Fmp4Index] reads from the whole file, and a
     * clip put together from parts, the last ones first and with seeks in between, is that file.
     */
    @Test(priority = 2)
    fun aClipComesInPartsByTheCamerasIndex(): Unit = runBlocking {
        val clip = listing().first { it.localTime.dayOfMonth == 18 && it.category == ClipCategory.NORMAL }
        for (side in CameraSide.entries) {
            val path = assertNotNull(ClipPlayback.source(clip, side, fullQuality = true)).path
            val whole = File(dir, "whole-$side").also { it.delete() }
            repo.download(path, FileSink(whole)).toList()
            val ix = assertNotNull(repo.clipIndex(path))
            val own = Fmp4Index.index(whole)
            assertEquals(whole.length(), ix.sizeBytes)
            assertEquals(listOf(own.initSize, own.trackId, own.timescale), listOf(ix.initSize, ix.trackId, ix.timescale))
            assertEquals(own.fragments, ix.fragments)
            assertNotNull(ClipLayout.of(ix), "the player can use it")

            // Seeks: each range is left at its first bytes, and the next one starts at once.
            val parts = File(dir, "parts-$side").also { it.delete() }
            for (n in 0 until 20) {
                val from = ix.fragments[n * 7 % ix.fragments.size].offset
                val first = withTimeout(5.seconds) { repo.downloadRange(path, parts, from, null, ix.etag).first() }
                assertTrue(first.bytes > from)
            }
            // The four quarters, last first; the end of a range is its last byte.
            val cuts = (0..4).map { ix.sizeBytes * it / 4 }
            for ((from, to) in cuts.zipWithNext().reversed()) {
                val last = repo.downloadRange(path, parts, from, to - 1, ix.etag).toList().last()
                assertTrue(last.done)
                assertEquals(to, last.bytes)
                assertEquals(ix.etag, last.etag)
            }
            assertTrue(whole.readBytes().contentEquals(parts.readBytes()), "$path from parts is the camera's file")

            // Another file under that name by now: refused, and nothing is written.
            val none = File(dir, "none-$side")
            val e = assertFailsWith<CameraApiException> { repo.downloadRange(path, none, 10, 20, "\"another\"").toList() }
            assertEquals("file_changed" to 412, e.code to e.httpStatus)
            assertFalse(none.exists())
        }
        // The low-res copy has an index too, and a file that is gone says so.
        assertNotNull(repo.clipIndex(assertNotNull(ClipPlayback.source(clip, CameraSide.FRONT)).path))
        val gone = assertFailsWith<CameraApiException> { repo.downloadRange("Normal/Front/NO20200101-000000-000001F.mp4", File(dir, "gone"), 0, null, null).toList() }
        assertEquals(ErrorCodes.NOT_FOUND to 404, gone.code to gone.httpStatus)
    }

    /** One request on recorderd's own socket (framed mode: `0x10` request, `0x11` response, docs/CONTRACTS.md). */
    private fun recorderd(request: String): String {
        SocketChannel.open(UnixDomainSocketAddress.of(File(dir, "rd.sock").path)).use { ch ->
            val body = request.encodeToByteArray()
            val out = ByteBuffer.allocate(5 + body.size).put(0x10).putInt(body.size).put(body)
            out.flip()
            while (out.hasRemaining()) ch.write(out)
            fun read(n: Int): ByteBuffer {
                val b = ByteBuffer.allocate(n)
                while (b.hasRemaining()) check(ch.read(b) >= 0) { "recorderd closed the socket" }
                b.flip()
                return b
            }
            val head = read(5)
            assertEquals(0x11, head.get().toInt())
            return Charsets.UTF_8.decode(read(head.getInt())).toString()
        }
    }

    /**
     * Settings with number options and with digit strings, as the app sends them, against the real
     * recorderd (camweb passes the values on as they are; `-mock` has its own settings, so this goes
     * to recorderd's socket).
     */
    @Test(priority = 3)
    fun recorderdTakesTheSettingsTheAppSends() {
        fun doc() = CoreMapping.settings(recorderd("""{"op":"settings_get"}"""))
        val before = doc()
        val wanted = mapOf("clip_length_s" to "120", "speaker_volume" to "0", "anti_flicker" to "60", "audio" to "false")
        for ((id, v) in wanted) {
            val spec = before.schema.first { it.id == id }
            assertTrue(spec.type == SettingType.BOOL || spec.options.any { it.value == v }, "$id offers $v: $spec")
            val reply = recorderd("""{"op":"settings_patch","values":${CoreMapping.settingsPatch(mapOf(id to v), before.schema)}}""")
            assertTrue("\"ok\":true" in reply, "$id=$v: $reply")
        }
        val after = doc()
        assertEquals(wanted, after.values.filterKeys { it in wanted })
        assertEquals(mapOf("audio" to "true"), KnownSettings.audioPatch(after, true), "the mic button finds recorderd's setting")
    }

    @Test(priority = 4)
    fun performanceArmedShowsLiveAndItsResultListsAClipThatPlays(): Unit = runBlocking {
        val t0 = System.nanoTime()
        fun now() = (System.nanoTime() - t0) / 1e9
        val states = Collections.synchronizedList(mutableListOf<Pair<Double, String>>())
        val samples = Collections.synchronizedList(mutableListOf<Pair<Double, Double>>())
        val results = Collections.synchronizedList(mutableListOf<CameraEvent.PerformanceResult>())
        // The dashboard's stream: the events socket with performance=1 (ConnectionManager.holdPerformance).
        val stream = launch(Dispatchers.Default) {
            repo.events(performance = true).collect { u ->
                when (u) {
                    is CameraUpdate.Performance -> samples += now() to u.sample.speedMps
                    is CameraUpdate.Event -> (u.event as? CameraEvent.PerformanceResult)?.let { results += it }
                    is CameraUpdate.State -> Unit
                }
                u.state.performance?.state?.let { s -> if (states.lastOrNull()?.second != s) states += now() to s }
            }
        }
        try {
            // perfd up (the stream asked for it): live samples flow before anything is armed.
            withTimeout(30.seconds) { while (samples.size < 10) delay(100) }
            // 0–50 km/h: the simulated drive gets there from both of its standstills (perf::sim).
            repo.setPerformanceTest(TestSetup(kind = Perf.ACCEL, preset = "custom", endSpeedMps = 50 / 3.6, unit = "kmh"))
            val armedAt = now()
            repo.performanceArm(null)
            // The state change reaches the open stream at once, without polling.
            withTimeout(5.seconds) { while (states.none { it.first >= armedAt && it.second in setOf(Perf.WAITING, Perf.ARMED, Perf.RUNNING) }) delay(50) }
            val shown = states.first { it.first >= armedAt && it.second in setOf(Perf.WAITING, Perf.ARMED, Perf.RUNNING) }.first - armedAt
            assertTrue(shown < 2.0, "armed state on the stream after $shown s")
            withTimeout(150.seconds) { while (results.isEmpty()) delay(200) }
            val doneAt = now()
            repo.performanceCancel()
            val seq = states.filter { it.first >= armedAt }.map { it.second }
            assertTrue(Perf.RUNNING in seq, "running shown while it ran: $seq")
            // Live samples while armed and running: at least 5 a second, never a 2 s gap.
            val live = samples.filter { it.first in armedAt..doneAt }.map { it.first }
            val rate = live.size / (doneAt - armedAt)
            assertTrue(rate >= 5.0, "%.1f samples/s while armed".format(rate))
            assertTrue(live.zipWithNext().all { (a, b) -> b - a < 2.0 }, "no gap of 2 s or more")
            assertTrue(samples.filter { it.first in armedAt..doneAt }.maxOf { it.second } > 50 / 3.6, "the speed rose past the target live")

            // The result names its clip (perf::clips resolves it on the card as it is read), and it plays.
            val id = results.first().resultId
            val detail = repo.performanceResult(id, 200)
            val ranges = detail.result.clips
            assertTrue(ranges.isNotEmpty(), "the result lists its clip: $detail")
            val listed = listing().associateBy { it.id }
            for (r in ranges) {
                val clip = assertNotNull(listed[r.clipId], "${r.clipId} is in the Library listing")
                assertTrue(r.clipFromS >= 0 && r.clipToS > r.clipFromS, "$r")
                val ix = playable(assertNotNull(ClipPlayback.source(clip, CameraSide.FRONT)).path)
                assertTrue(r.clipFromS < ix.durationS, "the run (from ${r.clipFromS} s) is in the fetched copy (${ix.durationS} s)")
            }

            // After a reconnect: a fresh connection finds the same result and clips, and they play.
            val again = CoreCameraRepository(ioTimeoutMs = 40_000, scratchDir = dir)
            again.bind(LinkBinding(0, "127.0.0.1", port, bundle.credentials, bundle.deviceKey))
            try {
                val d2 = again.performanceResult(id, 200)
                assertEquals(ranges.map { it.clipId }, d2.result.clips.map { it.clipId })
                assertTrue(again.performanceResults(20, null).items.any { it.id == id })
            } finally {
                again.bind(null)
            }
            playable(assertNotNull(ClipPlayback.source(listed.getValue(ranges.first().clipId), CameraSide.REAR)).path)
            println("performance: armed→state %.2f s, %.1f samples/s, result after %.1f s, clips %s".format(shown, rate, doneAt - armedAt, ranges.map { it.clipId }))
        } finally {
            stream.cancel()
        }
    }
}
