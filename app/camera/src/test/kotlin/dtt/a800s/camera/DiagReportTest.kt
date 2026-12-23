package dtt.a800s.camera

import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.logic.DiagReport
import dtt.a800s.camera.logic.ReportKind
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.time.Instant
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DiagReportTest {

    private fun zip(vararg entries: Pair<String, ByteArray>): ByteArray {
        val out = ByteArrayOutputStream()
        ZipOutputStream(out).use { z ->
            for ((n, b) in entries) {
                z.putNextEntry(ZipEntry(n))
                z.write(b)
                z.closeEntry()
            }
        }
        return out.toByteArray()
    }

    /** Marks what went through which rule, so the test sees that every file was redacted. */
    private val marker = object : DiagReport.Redaction {
        override fun text(s: String) = "T:" + s.replace("secretpass", "[secret]")
        override fun json(s: String) = "J:" + s.replace("secretpass", "[secret]")
    }

    @Test
    fun cameraBundleBecomesTextPartsUnderCamera() {
        val bytes = zip(
            "manifest.json" to """{"format":"dtt-diag-camera-v1"}""".toByteArray(),
            "logs/current.log" to "     1.000 netd: up\n".toByteArray(),
            "../evil.log" to "x".toByteArray(),
            "/abs.log" to "x".toByteArray(),
            "blob.bin" to byteArrayOf(0xff.toByte(), 0xfe.toByte(), 0x00, 0x80.toByte()),
            "big.log" to ByteArray(5000) { 'a'.code.toByte() },
        )
        val b = DiagReport.cameraParts(bytes, maxEntry = 4096)
        assertEquals(listOf("camera/manifest.json", "camera/logs/current.log"), b.parts.map { it.name })
        assertEquals(4, b.notes.size, b.notes.toString())
        assertTrue(b.notes.any { it.contains("big.log") } && b.notes.any { it.contains("blob.bin") })
        assertFailsWith<IllegalArgumentException> { DiagReport.cameraParts("not a zip".toByteArray()) }
        assertFailsWith<IllegalArgumentException> { DiagReport.cameraParts(zip()) }
    }

    @Test
    fun everyPartIsRedactedAndTheZipHoldsExactlyThePreview() {
        val parts = listOf(
            DiagReport.Part("report.json", """{"k":"secretpass"}"""),
            DiagReport.Part("app/app.log", "pass secretpass"),
            DiagReport.Part("camera/activity.jsonl", """{"a":1}"""),
        )
        val red = DiagReport.redact(parts, marker)
        assertEquals(listOf("J:", "T:", "J:"), red.map { it.text.take(2) })
        assertTrue(red.none { it.text.contains("secretpass") })

        val out = ByteArrayOutputStream()
        DiagReport.write(out, red, Instant.parse("2026-12-20T08:10:00Z"))
        val back = LinkedHashMap<String, String>()
        ZipInputStream(out.toByteArray().inputStream()).use { z ->
            while (true) {
                val e = z.nextEntry ?: break
                back[e.name] = z.readBytes().decodeToString()
            }
        }
        assertEquals(red.associate { it.name to it.text }, back)
    }

    @Test
    fun reportJsonAndCameraVersions() = runTest {
        val cam = FakeCameraRepository(
            TestFrames, backgroundScope,
            config = FakeCameraRepository.Config(latencyMs = 0, simulateDriving = false, startInPairingMode = true),
        ).also { it.bind(LinkBinding(networkHandle = 1)) }
        val b = cam.pairFinish(cam.pairStart("Pixel", PairingPassword.Code(cam.display.value.code!!)))
        assertTrue(cam.pressApprove())
        cam.pairConfirm(b)
        assertEquals(ErrorCodes.AUTH_REQUIRED, assertFailsWith<CameraApiException> { cam.diagnostics() }.code)
        cam.bind(LinkBinding(1, credentials = b.credentials))
        assertTrue(Feature.DIAGNOSTICS in cam.hello().features)
        assertEquals(ErrorCodes.INVALID_VALUE, assertFailsWith<CameraApiException> { cam.diagnostics(9) }.code)
        val bundle = DiagReport.cameraParts(cam.diagnostics(2))
        val versions = DiagReport.cameraVersions(bundle.parts).toMap()
        assertEquals("0.0.0-simulated (0)", versions["Camera release"])
        assertEquals("recorderd SIMULATED", versions["Recorder"])
        assertTrue(DiagReport.cameraLogLines(bundle.parts).any { it.contains("card write slow") })

        val json = DiagReport.reportJson(
            ReportKind.CAMERA, Instant.parse("2026-12-20T08:10:00Z"),
            listOf("app_version" to "1.2.0", "model" to null), versions.toList(),
            listOf("report.json", "camera/manifest.json"), listOf("camera: x"),
        )
        val o = Json.parseToJsonElement(json).jsonObject
        assertEquals(DiagReport.FORMAT, o["format"]!!.jsonPrimitive.content)
        assertEquals("camera", o["kind"]!!.jsonPrimitive.content)
        assertEquals(setOf("app_version"), o["app"]!!.jsonObject.keys)
        assertEquals(2, o["files"]!!.jsonArray.size)
    }

    @Test
    fun safeNames() {
        assertEquals("logs/card/boot-00012.log", DiagReport.safeName("logs/card/boot-00012.log"))
        for (bad in listOf("", "/etc/passwd", "a/../b", "a//b", "./a", "a\u0001b", "..")) {
            assertEquals(null, DiagReport.safeName(bad), bad)
        }
        assertFalse(DiagReport.safeName("x".repeat(300)) != null)
    }
}
