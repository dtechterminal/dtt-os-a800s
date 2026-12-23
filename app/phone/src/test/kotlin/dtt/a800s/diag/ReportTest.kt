package dtt.a800s.diag

import android.content.Intent
import dtt.a800s.camera.logic.DiagReport
import dtt.a800s.camera.logic.ProblemReport
import dtt.a800s.camera.logic.ReportKind
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.JoinFailure
import dtt.a800s.linkLine
import dtt.a800s.ui.system.ReportViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import java.time.Instant
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Report a problem: the screen's steps, the app's log file and its lines. */
@OptIn(ExperimentalCoroutinesApi::class)
class ReportTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private class FakeSource(var ready: Boolean = true, var failRedaction: Boolean = false) : ReportSource {
        var asked: Boolean? = null
        var saved: String? = null
        var opened: String? = null

        override fun cameraReady() = ready

        override suspend fun collect(kind: ReportKind, title: String, description: String, steps: String, withCamera: Boolean): ProblemReport.Inputs {
            asked = withCamera
            return ProblemReport.Inputs(
                kind, title, description, steps,
                appLog = "2026-12-20T08:00:00.000Z E Link: lost DTT-A800S-7F2C\n", liveLog = null, logcat = null, exits = null,
                device = listOf("App" to "1.0 (1)"), camera = null, notes = emptyList(),
                at = Instant.parse("2026-12-20T08:10:00Z"), repo = "o/r",
            )
        }

        override fun redaction(): DiagReport.Redaction {
            if (failRedaction) throw UnsatisfiedLinkError("no libdtt_core")
            return object : DiagReport.Redaction {
                override fun text(s: String) = s.replace("DTT-A800S-7F2C", "[ssid]")
                override fun json(s: String) = text(s)
            }
        }

        override suspend fun saveToDownloads(report: ProblemReport.Report, name: String): String {
            saved = name
            return "Download/DTT/$name"
        }

        override suspend fun share(report: ProblemReport.Report, name: String): Intent = Intent()
        override fun openUrl(url: String) { opened = url }
    }

    @Test
    fun describeCollectPreviewThenShare() = runTest {
        val main = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(main)
        val src = FakeSource()
        val vm = ReportViewModel(src, { Instant.parse("2026-12-20T08:10:00Z") }, main)
        assertFalse(vm.state.value.canCollect, "a description is required")
        vm.collect()
        assertIs<ReportViewModel.Phase.Edit>(vm.state.value.phase)

        vm.kind(ReportKind.CAMERA)
        vm.title("Lost the link")
        vm.description("The app lost DTT-A800S-7F2C every few minutes")
        vm.collect()
        assertIs<ReportViewModel.Phase.Collecting>(vm.state.value.phase)
        advanceUntilIdle()
        val p = assertIs<ReportViewModel.Phase.Preview>(vm.state.value.phase)
        assertEquals(true, src.asked)
        assertEquals("dtt-report-20261220-081000.zip", p.fileName)
        assertTrue(p.report.parts.none { it.text.contains("DTT-A800S-7F2C") }, "the preview is redacted")
        assertTrue(p.report.fields.description.contains("[ssid]"))

        vm.save()
        advanceUntilIdle()
        assertEquals(p.fileName, src.saved)
        assertTrue(vm.state.value.note!!.contains("Download/DTT/"))
        vm.openGitHub()
        advanceUntilIdle()
        assertTrue(src.opened!!.startsWith("https://github.com/o/r/issues/new?template=camera.yml"))

        vm.edit()
        assertIs<ReportViewModel.Phase.Edit>(vm.state.value.phase)
        assertEquals("Lost the link", vm.state.value.title, "the words stay for another try")
    }

    @Test
    fun noCameraAndNoRedactionMeansNothingToShare() = runTest {
        val main = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(main)
        val src = FakeSource(ready = false, failRedaction = true)
        val vm = ReportViewModel(src, work = main)
        vm.description("crash")
        vm.collect()
        advanceUntilIdle()
        assertEquals(false, src.asked, "the camera is not asked while it is not connected")
        assertIs<ReportViewModel.Phase.Failed>(vm.state.value.phase)
        vm.save()
        advanceUntilIdle()
        assertNull(src.saved, "nothing to save without a preview")
    }

    @Test
    fun logFileRotatesAtItsCap() {
        val dir = Files.createTempDirectory("applog").toFile()
        try {
            val f = LogFile(dir, maxBytes = 1000)
            repeat(30) { f.append(listOf("line $it " + "x".repeat(80))) }
            val files = f.files()
            assertEquals(listOf("app-1.log", "app-0.log"), files.map { it.name }, "oldest first")
            assertTrue(files.all { it.length() <= 1000 })
            val all = files.joinToString("") { it.readText() }.lines().filter { it.isNotEmpty() }
            assertEquals("line 29 " + "x".repeat(80), all.last())
            assertTrue(all.size < 30, "the oldest lines are gone")
            assertTrue(File(dir, "app-2.log").exists().not())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun logLines() {
        val t = IllegalStateException("bad state", RuntimeException("root"))
        val l = LogFile.line(Instant.parse("2026-12-20T08:10:00.123Z").toEpochMilli(), 'E', "Link", "two\nlines", t)
        val lines = l.lines()
        assertEquals("2026-12-20T08:10:00.123Z E Link: two ⏎ lines", lines[0])
        assertEquals("    java.lang.IllegalStateException: bad state", lines[1])
        assertTrue(lines.any { it == "    caused by java.lang.RuntimeException: root" })
        assertTrue(lines.count { it.startsWith("        at ") } in 1..24)
    }

    @Test
    fun linkLines() {
        assertEquals("connecting (attempt 2, last failure AUTHENTICATION)", linkLine(ConnectionState.Connecting(2, JoinFailure.AUTHENTICATION)))
        assertEquals(
            "disconnected: unknown_key: revoked, Wi-Fi off, not retrying",
            linkLine(ConnectionState.Disconnected(null, problem = "unknown_key: revoked", wifiOff = true, retrying = false)),
        )
        assertEquals("connected", linkLine(ConnectionState.Connected(1, Instant.EPOCH)))
    }
}
