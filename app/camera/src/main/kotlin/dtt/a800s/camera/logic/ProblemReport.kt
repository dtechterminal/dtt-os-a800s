package dtt.a800s.camera.logic

import java.time.Instant

/**
 * Report a problem, put together (docs/DIAGNOSTICS.md): what the phone collected, redacted, as
 * the preview shows it, the zip holds it and the GitHub form receives it. Pure; unit-tested.
 */
object ProblemReport {

    /** What the phone collected, raw. Null logs were not available (a note says why, if known). */
    class Inputs(
        val kind: ReportKind,
        val title: String,
        val description: String,
        val steps: String,
        val appLog: String?,
        val liveLog: String?,
        val logcat: String?,
        val exits: String?,
        /** App, phone and Android versions, as `label → value`. */
        val device: List<Pair<String, String?>>,
        /** The camera's bundle (`GET /api/v1/diagnostics`), if it was asked for and came. */
        val camera: ByteArray?,
        val notes: List<String>,
        val at: Instant,
        /** The GitHub repository (`owner/name`) the issue goes to. */
        val repo: String,
    )

    class Report(
        val kind: ReportKind,
        /** Every file in the zip, redacted, in zip order: exactly what the preview lists. */
        val parts: List<DiagReport.Part>,
        val fields: IssueReport.Fields,
        val url: String,
        val notes: List<String>,
    ) {
        val bytes: Long get() = parts.sumOf { it.bytes.toLong() }
    }

    fun assemble(i: Inputs, r: DiagReport.Redaction): Report {
        val notes = i.notes.toMutableList()
        val raw = ArrayList<DiagReport.Part>()
        i.appLog?.let { raw += DiagReport.Part("app/app.log", it) }
        i.liveLog?.let { raw += DiagReport.Part("app/live.log", it) }
        i.logcat?.let { raw += DiagReport.Part("app/logcat.txt", it) }
        i.exits?.let { raw += DiagReport.Part("app/exits.txt", it) }
        if (i.camera != null) {
            try {
                val b = DiagReport.cameraParts(i.camera)
                raw += b.parts
                notes += b.notes
            } catch (e: IllegalArgumentException) {
                notes += "camera: the bundle could not be read (${e.message})"
            }
        }
        val body = DiagReport.redact(raw, r)

        val title = r.text(IssueReport.title(i.kind, i.title))
        val description = r.text(i.description.trim())
        val steps = r.text(i.steps.trim())
        val camera = DiagReport.cameraVersions(body)
        val versions = r.text(IssueReport.versions(i.device + camera))
        val app = DiagReport.lines(body, "app/app.log")
        val live = DiagReport.lines(body, "app/live.log")
        val cam = DiagReport.cameraLogLines(body)
        val sources = when (i.kind) {
            ReportKind.CAMERA -> listOf("camera" to cam, "app" to app)
            ReportKind.APP -> listOf("app" to app, "camera" to cam)
            ReportKind.ANDROID_AUTO -> listOf("live" to live, "app" to app, "camera" to cam)
        }
        val fields = IssueReport.Fields(title, description, steps, versions, IssueReport.excerpt(sources))
        val url = IssueReport.url(i.repo, i.kind, fields)

        val names = listOf(REPORT, ISSUE) + body.map { it.name }
        val report = DiagReport.Part(
            REPORT,
            r.json(DiagReport.reportJson(i.kind, i.at, i.device, camera, names, notes)),
        )
        val issue = DiagReport.Part(ISSUE, IssueReport.markdown(i.kind, fields))
        return Report(i.kind, listOf(report, issue) + body, fields, url, notes)
    }

    const val REPORT = "report.json"
    const val ISSUE = "issue.md"

    /** `dtt-report-20261220-081000.zip` (UTC). */
    fun fileName(at: Instant): String =
        "dtt-report-" + at.toString().take(19).replace("-", "").replace(":", "").replace('T', '-') + ".zip"
}
