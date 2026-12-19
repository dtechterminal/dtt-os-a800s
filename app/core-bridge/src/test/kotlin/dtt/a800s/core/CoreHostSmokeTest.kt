package dtt.a800s.core

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ClientCredentials
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.camera.LinkBinding
import dtt.a800s.camera.RecordingState
import dtt.a800s.camera.Still
import kotlinx.coroutines.runBlocking
import org.testng.annotations.AfterClass
import org.testng.annotations.BeforeClass
import org.testng.annotations.Test
import uniffi.dtt_core.parseClipName
import uniffi.dtt_core.parseGpsLog
import uniffi.dtt_core.reconnectDelayMs
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.util.concurrent.ConcurrentHashMap
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertTrue

/**
 * Opt-in (group "host"): loads a host build of libdtt_core through JNA and drives
 * [CoreCameraRepository] against a minimal in-process HTTP stand-in for the camera. Checks the
 * bindings load (UniFFI checksums), the blocking calls run, requests are signed, and the
 * mapping. It cannot check `android_setsocknetwork`: on a non-Android host core refuses a
 * network handle, so this test binds with handle 0 (none).
 */
@Test(groups = ["host"])
class CoreHostSmokeTest {
    private lateinit var server: HttpServer
    private val seen = ConcurrentHashMap<String, Map<String, String>>()
    private val bodies = ConcurrentHashMap<String, String>()
    private val epoch = "5e560bcdeef6592b"

    @BeforeClass
    fun start() {
        server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/api/v1/") { ex -> handle(ex) }
        server.start()
    }

    @AfterClass(alwaysRun = true)
    fun stop() = server.stop(0)

    private fun handle(ex: HttpExchange) {
        val path = ex.requestURI.path
        seen[ex.requestMethod + " " + path] = ex.requestHeaders.entries.associate { it.key.lowercase() to it.value.first() }
        bodies[ex.requestMethod + " " + path] = ex.requestBody.readBytes().decodeToString()
        ex.responseHeaders.add("Dtt-Time", (System.currentTimeMillis() / 1000).toString())
        ex.responseHeaders.add("Dtt-Epoch", epoch)
        fun json(code: Int, body: String) {
            ex.responseHeaders.add("Content-Type", "application/json")
            val b = body.toByteArray()
            ex.sendResponseHeaders(code, b.size.toLong())
            ex.responseBody.use { it.write(b) }
        }
        when (ex.requestMethod + " " + path) {
            "GET /api/v1/hello" -> json(
                200,
                """{"api":1,"api_revision":"1.0","product":"dtt-os-a800s","model":"A800S","camera_id":"3f9a1c0e5b7d2468",
                   "ssid":"DTT-A800S-3F9A","epoch":"$epoch","time":"2026-12-18T09:00:00Z","time_valid":false,"paired":true,
                   "pairing":{"state":"open","code_expires_in_s":87,"attempts_left":5},"web_login":{"state":"closed"},
                   "features":["events","live","files","gps","settings","actions","time","network","clients","update"]}""",
            )
            "GET /api/v1/status" -> json(200, """{"recording":{"state":"recording","mode":"normal","audio":true,"since":"2026-12-18T08:00:00Z","event_active":false}}""")
            "GET /api/v1/still/front" -> {
                if (ex.requestHeaders.getFirst("If-None-Match") == "\"s1\"") {
                    ex.sendResponseHeaders(304, -1)
                } else {
                    ex.responseHeaders.add("Content-Type", "image/jpeg")
                    ex.responseHeaders.add("ETag", "\"s1\"")
                    ex.responseHeaders.add("Dtt-Refresh-S", "4")
                    ex.responseHeaders.add("Dtt-Captured-At", "2026-12-18T09:00:01Z")
                    val b = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 1, 2, 3)
                    ex.sendResponseHeaders(200, b.size.toLong())
                    ex.responseBody.use { it.write(b) }
                }
            }
            "GET /api/v1/files" -> json(
                200,
                """{"items":[{"id":"Event/EV20261217-101642-000201","category":"Event","type":"EV","local_time":"2026-12-17T10:16:42","index":201,
                   "duration_s":60.0,"protected":true,"reason":"gsensor","hashed":true,"files":[{"camera":"front","name":"EV20261217-101642-000201F.mp4",
                   "path":"Event/Front/EV20261217-101642-000201F.mp4","size_bytes":61234567,"modified_at":"2026-12-17T04:47:42Z","kind":"video",
                   "growing":false,"thumb":true}]}],"next_cursor":null}""",
            )
            "GET /api/v1/settings" -> json(200, """{"schema":[{"id":"Audio","group":"Recording","label":"Microphone","type":"bool","apply":"live"}],"values":{"Audio":true}}""")
            "PATCH /api/v1/settings" -> json(200, """{"applied":{"Audio":"live"}}""")
            else -> json(404, """{"error":{"code":"not_found","message":"no route"}}""")
        }
    }

    private fun repo(port: Int = server.address.port, signed: Boolean = true) = CoreCameraRepository(ioTimeoutMs = 5_000).also {
        it.bind(LinkBinding(0, "127.0.0.1", port, if (signed) ClientCredentials("0123456789abcdef", ByteArray(32) { i -> i.toByte() }) else null))
    }

    @Test
    fun freeFunctionsLoad() {
        assertEquals(listOf(1_000uL, 2_000uL, 4_000uL, 8_000uL, 15_000uL), (0u..4u).map { reconnectDelayMs(it) })
        assertEquals("Event/EV20261217-101642-000201", parseClipName("EV20261217-101642-000201F.mp4").clipId)
    }

    @Test
    fun gpsColumnsConvertedOnceThroughCore() {
        // Column 5 = heading in 0.01°, column 6 = speed in cm/s: core converts, the mapping doesn't.
        val p = parseGpsLog("\$V02\n1797584400,A,12.971600,77.594600,27012,1000,0,0,0,x,0,0,0\n").map(CoreMapping::gpsPoint).single()
        assertEquals(36.0, p.speed)
        assertEquals(270.12, p.heading)
    }

    @Test
    fun helloThroughCore(): Unit = runBlocking {
        val h = repo(signed = false).hello()
        assertEquals("DTT-A800S-3F9A", h.ssid)
        assertEquals(
            setOf(
                Feature.EVENTS, Feature.LIVE, Feature.FILES, Feature.GPS, Feature.SETTINGS, Feature.ACTIONS, Feature.TIME,
                Feature.NETWORK, Feature.CLIENTS, Feature.UPDATE,
            ),
            h.features,
            "what the repository implements (network and clients for Paired phones, S9)",
        )
    }

    @Test
    fun signedCallsCarryTheSignature(): Unit = runBlocking {
        val r = repo()
        assertEquals(RecordingState.RECORDING, r.status().recording?.state)
        val h = seen.getValue("GET /api/v1/status")
        for (k in listOf("dtt-key-id", "dtt-epoch", "dtt-timestamp", "dtt-nonce", "dtt-signature")) assertTrue(k in h, "missing $k in $h")
        assertEquals("0123456789abcdef", h["dtt-key-id"])
    }

    @Test
    fun stillWithEtag(): Unit = runBlocking {
        val r = repo()
        val f = assertIs<Still.Frame>(r.still(CameraSide.FRONT))
        assertEquals(4, f.refreshS)
        assertIs<Still.NotModified>(r.still(CameraSide.FRONT, ifNoneMatch = f.etag))
    }

    @Test
    fun filesAndSettings(): Unit = runBlocking {
        val r = repo()
        val c = r.files(FileQuery()).items.single()
        assertTrue(c.protected)
        assertEquals("true", r.settings().values["Audio"])
        assertEquals(mapOf("Audio" to ApplyMode.LIVE), r.updateSettings(mapOf("Audio" to "false")))
        assertTrue("\"Audio\":false" in bodies.getValue("PATCH /api/v1/settings"), bodies.toString())
    }

    @Test
    fun refusedConnectionIsNotConnected(): Unit = runBlocking {
        val closed = ServerSocket(0).use { it.localPort }
        val e = assertFailsWith<CameraApiException> { repo(port = closed).hello() }
        assertEquals(ErrorCodes.NOT_CONNECTED, e.code)
    }
}
