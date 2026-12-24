package dtt.a800s.camera.logic

import dtt.a800s.i18n.trKey
import dtt.a800s.i18n.trOf
import java.net.URLEncoder
import java.nio.charset.StandardCharsets

/**
 * What a problem report is about. Each kind opens its own GitHub issue form,
 * `.github/ISSUE_TEMPLATE/<template>`, whose title prefix and labels these mirror.
 */
enum class ReportKind(val wire: String, val template: String, val label: String, val title: String) { // title: English for GitHub, trOf() on the screen
    CAMERA("camera", "camera.yml", "camera", trKey("The camera")),
    APP("app", "app.yml", "app", trKey("The app")),
    ANDROID_AUTO("android_auto", "android-auto.yml", "android-auto", trKey("Android Auto")),
}

/**
 * The GitHub issue that Settings › System › Report a problem opens (docs/DIAGNOSTICS.md): the
 * new-issue page of the kind's form, prefilled by field id. The field ids are the forms' ids in
 * forms in `.github/ISSUE_TEMPLATE`; keep them in step. Everything here is already redacted text:
 * this only picks, trims and encodes. Pure; unit-tested.
 */
object IssueReport {
    const val FIELD_DESCRIPTION = "description"
    const val FIELD_STEPS = "steps"
    const val FIELD_VERSIONS = "versions"
    const val FIELD_LOGS = "logs"

    /** GitHub answers 414 a little above 8 KiB of URL; stay well below. */
    const val MAX_URL = 7500
    const val MAX_TITLE = 120
    const val MAX_DESCRIPTION = 2000
    const val MAX_STEPS = 1000
    const val MAX_VERSIONS = 1200
    /** Lines picked for the excerpt before the URL limit trims it. */
    const val EXCERPT_LINES = 80
    const val MAX_LINE = 240

    data class Fields(
        val title: String,
        val description: String,
        val steps: String = "",
        val versions: String = "",
        /** The excerpt, oldest first; the oldest lines go first when the URL is too long. */
        val logs: List<String> = emptyList(),
    )

    /** "[camera] Card error after a reboot": the form's title prefix, then the user's words on one line. */
    fun title(kind: ReportKind, text: String): String {
        val words = text.replace(Regex("\\s+"), " ").trim().ifEmpty { "${kind.title}: problem report" }
        return "[${kind.label}] " + words.take(MAX_TITLE)
    }

    /**
     * The new-issue URL for [repo] (`owner/name`). Title, description, steps and versions are cut
     * to their caps; the log excerpt then loses its oldest lines until the whole URL fits
     * [maxUrl], with a note saying how many are only in the zip.
     */
    fun url(repo: String, kind: ReportKind, f: Fields, maxUrl: Int = MAX_URL): String {
        // Caps on the encoded text too: non-Latin words take up to 9 bytes a character in a URL.
        val head = "https://github.com/$repo/issues/new?template=${enc(kind.template)}" +
            "&labels=${enc("bug," + kind.label)}" +
            "&title=${fit(f.title, MAX_TITLE + 20, 600)}" +
            "&$FIELD_DESCRIPTION=${fit(f.description, MAX_DESCRIPTION, 3000)}" +
            (if (f.steps.isNotBlank()) "&$FIELD_STEPS=${fit(f.steps, MAX_STEPS, 1200)}" else "") +
            (if (f.versions.isNotBlank()) "&$FIELD_VERSIONS=${fit(f.versions, MAX_VERSIONS, 1500)}" else "")
        if (f.logs.isEmpty()) return head
        var lines = f.logs
        var dropped = 0
        while (true) {
            val text = (if (dropped > 0) listOf("… $dropped earlier lines are in the report zip") else emptyList<String>()) + lines
            val url = "$head&$FIELD_LOGS=${enc(text.joinToString("\n"))}"
            if (url.length <= maxUrl || lines.isEmpty()) return if (lines.isEmpty()) head else url
            // Drop a share at a time so long excerpts settle quickly.
            val n = maxOf(1, lines.size / 8)
            lines = lines.drop(n)
            dropped += n
        }
    }

    /**
     * The log excerpt: per source (`app`, `live`, `camera`…), the lines that look like trouble
     * (warnings, errors, crashes, timeouts, a lost link) and the last few lines, each prefixed
     * with its source, at most [max] lines. Sources keep their own order (oldest first).
     */
    fun excerpt(sources: List<Pair<String, List<String>>>, max: Int = EXCERPT_LINES, tail: Int = 6): List<String> {
        val live = sources.filter { it.second.isNotEmpty() }
        if (live.isEmpty() || max <= 0) return emptyList()
        val share = maxOf(tail + 2, max / live.size)
        val out = ArrayList<String>()
        for ((name, lines) in live) {
            val picked = sortedSetOf<Int>()
            lines.indices.filter { interesting(lines[it]) }.takeLast(share - tail).forEach { picked += it }
            (maxOf(0, lines.size - tail) until lines.size).forEach { picked += it }
            picked.toList().takeLast(share).forEach { out += "[$name] " + lines[it].take(MAX_LINE) }
        }
        return out.takeLast(max)
    }

    private val TROUBLE = Regex(
        "(?i)\\b(error|err|fail(ed|ure)?|fatal|panic|crash(ed)?|exception|timed? ?out|refused|denied|lost|" +
            "killed|oom|abort(ed)?|unavailable|exited|warn(ing)?|card error|overheat|throttl\\w*)\\b",
    )
    // AppLog lines: "2026-12-20T08:10:00.123Z W Tag: …"; logcat threadtime: "… 1234 1250 E Tag: …".
    private val LEVEL = Regex("^\\S+\\s+([WEF])\\s|\\s\\d+\\s+\\d+\\s+([WEF])\\s")

    fun interesting(line: String): Boolean = LEVEL.containsMatchIn(line) || TROUBLE.containsMatchIn(line)

    /** `key: value` lines for the Versions field, blanks left out. */
    fun versions(entries: List<Pair<String, String?>>): String =
        entries.filter { !it.second.isNullOrBlank() }.joinToString("\n") { (k, v) -> "$k: ${v!!.replace('\n', ' ').trim()}" }

    /** issue.md in the zip: the same issue as the form shows it, with the excerpt uncut. */
    fun markdown(kind: ReportKind, f: Fields): String = buildString {
        append("<!-- ").append(kind.template).append(" -->\n")
        append("# ").append(f.title).append("\n\n")
        append("### What happened?\n\n").append(f.description.trim().ifEmpty { "_No description._" }).append("\n\n")
        if (f.steps.isNotBlank()) append("### Steps to reproduce\n\n").append(f.steps.trim()).append("\n\n")
        if (f.versions.isNotBlank()) append("### Versions\n\n```text\n").append(f.versions.trim()).append("\n```\n\n")
        if (f.logs.isNotEmpty()) append("### Log excerpt\n\n```text\n").append(f.logs.joinToString("\n")).append("\n```\n")
    }

    /** [s] cut to [chars] characters and then to [encoded] URL bytes, encoded. */
    private fun fit(s: String, chars: Int, encoded: Int): String {
        var t = s.trim()
        if (t.length > chars) t = t.take(chars - 1) + "…"
        var e = enc(t)
        while (e.length > encoded && t.length > 1) {
            t = t.removeSuffix("…").let { it.take(it.length * 3 / 4) } + "…"
            e = enc(t)
        }
        return e
    }

    /** Query encoding as GitHub reads it: spaces as %20 (a `+` would stay a plus in a textarea). */
    fun enc(s: String): String = URLEncoder.encode(s, StandardCharsets.UTF_8).replace("+", "%20")
}
