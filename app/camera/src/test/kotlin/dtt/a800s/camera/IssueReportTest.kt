package dtt.a800s.camera

import dtt.a800s.camera.logic.IssueReport
import dtt.a800s.camera.logic.ReportKind
import org.testng.annotations.Test
import java.io.File
import java.net.URI
import java.net.URLDecoder
import java.nio.charset.StandardCharsets
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class IssueReportTest {

    private fun query(url: String): Map<String, String> = URI(url).rawQuery.split('&').associate {
        it.substringBefore('=') to URLDecoder.decode(it.substringAfter('='), StandardCharsets.UTF_8)
    }

    @Test
    fun urlOpensTheKindsFormWithItsFields() {
        val f = IssueReport.Fields(
            title = IssueReport.title(ReportKind.ANDROID_AUTO, "  Live view\nfreezes  "),
            description = "Picture stops after 2 min + the car shows \"Connecting\" & nothing else",
            steps = "1. Start AA\n2. Wait",
            versions = IssueReport.versions(listOf("App" to "1.2.0 (10200)", "Camera release" to null, "Android" to "17")),
            logs = listOf("[app] 2026-12-20T08:10:00.000Z W LivePlayer: stalled 2000 ms"),
        )
        val url = IssueReport.url("dtechterminal/dtt-os-a800s", ReportKind.ANDROID_AUTO, f)
        assertTrue(url.startsWith("https://github.com/dtechterminal/dtt-os-a800s/issues/new?template=android-auto.yml&"), url)
        assertFalse(url.contains('+'), "spaces are %20, so a + in the text stays a plus: $url")
        val q = query(url)
        assertEquals("[android-auto] Live view freezes", q["title"])
        assertEquals("bug,android-auto", q["labels"])
        assertEquals(f.description, q["description"])
        assertEquals("1. Start AA\n2. Wait", q["steps"])
        assertEquals("App: 1.2.0 (10200)\nAndroid: 17", q["versions"])
        assertEquals(f.logs.single(), q["logs"])
    }

    @Test
    fun longExcerptsLoseTheirOldestLinesFirst() {
        val logs = (1..400).map { "[camera] %10.3f recorderd: line %d with some words to make it long".format(it * 1.5, it) }
        val f = IssueReport.Fields(IssueReport.title(ReportKind.CAMERA, "Card error"), "x".repeat(5000), versions = "Camera: 1.0", logs = logs)
        val url = IssueReport.url("o/r", ReportKind.CAMERA, f)
        assertTrue(url.length <= IssueReport.MAX_URL, "${url.length}")
        val q = query(url)
        val kept = q.getValue("logs").lines()
        assertTrue(kept.first().startsWith("… ") && kept.first().endsWith("earlier lines are in the report zip"), kept.first())
        assertEquals(logs.last(), kept.last(), "the newest line stays")
        assertTrue(q.getValue("description").length <= IssueReport.MAX_DESCRIPTION)
    }

    @Test
    fun nonLatinTextStillFitsTheUrl() {
        val f = IssueReport.Fields("[app] " + "ऐप".repeat(100), "कैमरा बंद हो गया ".repeat(400), steps = "步骤 ".repeat(500), versions = "v".repeat(2000), logs = listOf("[app] E x: y"))
        val url = IssueReport.url("o/r", ReportKind.APP, f)
        assertTrue(url.length <= IssueReport.MAX_URL, "${url.length}")
        assertTrue(query(url).containsKey("logs"))
    }

    @Test
    fun excerptKeepsTroubleAndTheLastLinesPerSource() {
        val app = (1..200).map { i ->
            when (i) {
                50 -> "2026-12-20T08:00:50.000Z E CameraLink: join failed: timeout"
                120 -> "2026-12-20T08:02:00.000Z I Library: list 120 clips"
                else -> "2026-12-20T08:00:00.000Z I Link: tick $i"
            }
        }
        val camera = listOf("     3.000 recorderd: started", "    40.000 supervisor: recorderd exited with status 139", "    41.000 supervisor: restarting recorderd")
        val ex = IssueReport.excerpt(listOf("app" to app, "live" to emptyList(), "camera" to camera))
        assertTrue(ex.contains("[app] " + app[49]), "the error line")
        assertFalse(ex.contains("[app] " + app[119]), "an ordinary line in the middle")
        assertTrue(ex.contains("[app] " + app.last()), "the last line")
        assertEquals(camera.map { "[camera] $it" }, ex.filter { it.startsWith("[camera]") })
        assertTrue(ex.size <= IssueReport.EXCERPT_LINES)
    }

    @Test
    fun interestingLines() {
        assertTrue(IssueReport.interesting("12-20 08:10:00.123  1234  1250 E AndroidRuntime: FATAL"))
        assertTrue(IssueReport.interesting("2026-12-20T08:10:00.000Z W Dtt: slow"))
        assertTrue(IssueReport.interesting("    12.000 kernel: <3>mmc0: card error"))
        assertFalse(IssueReport.interesting("2026-12-20T08:10:00.000Z I Library: 12 clips"))
        assertFalse(IssueReport.interesting("    12.000 recorderd: errors=0 terminal"), "errors= is a count, not an error")
    }

    @Test
    fun markdownCarriesTheWholeExcerpt() {
        val f = IssueReport.Fields("[app] Crash", "It crashed", versions = "App: 1", logs = listOf("a", "b"))
        val md = IssueReport.markdown(ReportKind.APP, f)
        assertTrue(md.contains("### What happened?\n\nIt crashed"))
        assertTrue(md.contains("```text\nApp: 1\n```"))
        assertTrue(md.contains("```text\na\nb\n```"))
        assertFalse(md.contains("Steps to reproduce"))
    }

    /** The field ids and labels must be the issue forms' (`.github/ISSUE_TEMPLATE`). */
    @Test
    fun formsHaveTheFieldsTheAppFills() {
        val dir = File(System.getProperty("dtt.vectors") ?: "../../contracts/vectors").resolve("../../.github/ISSUE_TEMPLATE")
        if (!dir.isDirectory) return // a checkout without the repository root
        for (kind in ReportKind.entries) {
            val form = dir.resolve(kind.template).readText()
            for (id in listOf(IssueReport.FIELD_DESCRIPTION, IssueReport.FIELD_STEPS, IssueReport.FIELD_VERSIONS, IssueReport.FIELD_LOGS)) {
                assertTrue(Regex("(?m)^\\s+id: $id$").containsMatchIn(form), "${kind.template} has no field $id")
            }
            assertTrue(form.contains("title: \"[${kind.label}] \""), "${kind.template} title prefix")
            assertTrue(form.contains("labels: [\"bug\", \"${kind.label}\"]"), "${kind.template} labels")
        }
    }
}
