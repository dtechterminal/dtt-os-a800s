package dtt.a800s.camera

import dtt.a800s.camera.logic.DiagReport
import dtt.a800s.camera.logic.IssueReport
import dtt.a800s.camera.logic.ProblemReport
import dtt.a800s.camera.logic.ReportKind
import org.testng.annotations.Test
import java.io.ByteArrayOutputStream
import java.time.Instant
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class ProblemReportTest {

    /**
     * A stand-in for dtt_core's rules (those are tested in core/src/redact.rs): the known secrets
     * and MAC addresses. Counts its calls, so the test sees that nothing skipped it.
     */
    private class StandIn(private val secrets: List<String>) : DiagReport.Redaction {
        var calls = 0
        private val mac = Regex("\\b([0-9a-f]{2}:[0-9a-f]{2}:[0-9a-f]{2}):[0-9a-f]{2}:[0-9a-f]{2}:[0-9a-f]{2}\\b", RegexOption.IGNORE_CASE)
        private fun rules(s: String): String {
            calls++
            var t = s
            secrets.forEach { t = t.replace(it, "[secret]") }
            return mac.replace(t) { it.groupValues[1] + ":xx:xx:xx" }
        }
        override fun text(s: String) = rules(s)
        override fun json(s: String) = rules(s)
    }

    private fun cameraZip(): ByteArray {
        val out = ByteArrayOutputStream()
        ZipOutputStream(out).use { z ->
            for ((n, t) in listOf(
                "manifest.json" to """{"format":"dtt-diag-camera-v1"}""",
                "versions.json" to """{"release":{"version":"1.3.0","counter":13},"git_rev":"0123456789ab","recorder":"recorderd"}""",
                "logs/current.log" to "     2.000 netd: sta 10:20:30:40:50:60 joined HomeNet-5G\n    44.000 supervisor: recorderd exited with status 139\n",
            )) {
                z.putNextEntry(ZipEntry(n))
                z.write(t.toByteArray())
                z.closeEntry()
            }
        }
        return out.toByteArray()
    }

    private fun inputs(kind: ReportKind = ReportKind.CAMERA, camera: ByteArray? = cameraZip()) = ProblemReport.Inputs(
        kind = kind,
        title = "Recorder restarts on HomeNet-5G",
        description = "After joining HomeNet-5G the recorder restarted. Passphrase hunter2-long",
        steps = "",
        appLog = "2026-12-20T08:00:00.000Z I Link: joined DTT-A800S-7F2C\n2026-12-20T08:00:05.000Z E Link: lost the camera\n",
        liveLog = null,
        logcat = "12-20 08:00:00.000  100  110 I Dtt: ok\n",
        exits = null,
        device = listOf("App" to "1.3.0 (10300)", "Android" to "17 (API 37)", "Phone" to "Google Pixel 9"),
        camera = camera,
        notes = listOf("live: not installed"),
        at = Instant.parse("2026-12-20T08:10:00Z"),
        repo = "dtechterminal/dtt-os-a800s",
    )

    private val secrets = listOf("HomeNet-5G", "hunter2-long", "DTT-A800S-7F2C")

    @Test
    fun everythingSharedIsRedacted() {
        val r = StandIn(secrets)
        val rep = ProblemReport.assemble(inputs(), r)
        assertEquals(
            listOf("report.json", "issue.md", "app/app.log", "app/logcat.txt", "camera/manifest.json", "camera/versions.json", "camera/logs/current.log"),
            rep.parts.map { it.name },
        )
        val everything = rep.parts.joinToString("\n") { it.text } + rep.url + rep.fields.toString()
        for (s in secrets + "10:20:30:40:50:60" + "40:50:60") assertFalse(everything.contains(s), s)
        assertFalse(IssueReport.enc("HomeNet-5G").let { rep.url.contains(it) })
        assertTrue(rep.parts.first { it.name == "camera/logs/current.log" }.text.contains("10:20:30:xx:xx:xx"))
        assertTrue(rep.fields.title.startsWith("[camera] Recorder restarts on [secret]"), rep.fields.title)
        assertTrue(rep.fields.description.contains("Passphrase [secret]"))
    }

    @Test
    fun issueCarriesVersionsAndTheTroubleLines() {
        val rep = ProblemReport.assemble(inputs(), StandIn(secrets))
        assertTrue(rep.fields.versions.contains("App: 1.3.0 (10300)"))
        assertTrue(rep.fields.versions.contains("Camera release: 1.3.0 (13)"))
        assertTrue(rep.fields.versions.contains("Camera git: 0123456789ab"))
        assertEquals("[camera]", rep.fields.logs.first().substringBefore(' '), "camera lines first for a camera report")
        assertTrue(rep.fields.logs.any { it.contains("recorderd exited with status 139") })
        assertTrue(rep.fields.logs.any { it.contains("[app]") && it.contains("lost the camera") })
        assertTrue(rep.url.length <= IssueReport.MAX_URL)
        assertTrue(rep.url.contains("template=camera.yml"))
        val issue = rep.parts.first { it.name == "issue.md" }.text
        assertTrue(issue.contains("### Log excerpt"))
        val report = rep.parts.first { it.name == "report.json" }.text
        assertTrue(report.contains("\"kind\": \"camera\"") && report.contains("live: not installed"), report)
    }

    @Test
    fun aBrokenCameraBundleBecomesANote() {
        val rep = ProblemReport.assemble(inputs(ReportKind.ANDROID_AUTO, camera = "oops".toByteArray()), StandIn(secrets))
        assertTrue(rep.parts.none { it.name.startsWith("camera/") })
        assertTrue(rep.notes.any { it.startsWith("camera: the bundle could not be read") })
        assertTrue(rep.url.contains("template=android-auto.yml"))
        assertEquals("dtt-report-20261220-081000.zip", ProblemReport.fileName(Instant.parse("2026-12-20T08:10:00.123Z")))
    }
}
