package dtt.a800s.camera.logic

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.charset.StandardCharsets
import java.time.Instant
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

/**
 * The problem report zip the app saves (`dtt-diag-report-v1`, docs/DIAGNOSTICS.md):
 *
 * ```
 * report.json      kind, time, device and app versions, the file list
 * issue.md         the issue as the GitHub form shows it, excerpt uncut
 * app/app.log      this app's log (AppLog), app/live.log the "A800S live" package's
 * app/logcat.txt   this app's own logcat lines
 * camera/…         the camera's bundle (`GET /api/v1/diagnostics`, `dtt-diag-camera-v1`)
 * ```
 *
 * Every file is text and goes through [redact] before the preview shows it; the zip holds exactly
 * the previewed parts. The camera redacts its bundle itself; the app redacts it again with the
 * secrets it knows (the hotspot name and passphrase). Pure; unit-tested.
 */
object DiagReport {
    const val FORMAT = "dtt-diag-report-v1"
    const val CAMERA_FORMAT = "dtt-diag-camera-v1"
    const val MAX_ENTRY = 4 * 1024 * 1024
    const val MAX_TOTAL = 24 * 1024 * 1024

    /** The shared rules of `dtt_core::redact` (through UniFFI in the app; a stand-in in tests). */
    interface Redaction {
        fun text(s: String): String

        /** JSON or JSON lines: redacted by key as well as by value. */
        fun json(s: String): String
    }

    class Part(val name: String, val text: String) {
        val bytes: Int get() = text.toByteArray().size
    }

    class CameraBundle(val parts: List<Part>, val notes: List<String>)

    /**
     * The camera's bundle as parts under `camera/`: text entries only, each at most [maxEntry]
     * bytes and [maxTotal] in all. Anything else becomes a note. Throws [IllegalArgumentException]
     * when [zip] is not a zip.
     */
    fun cameraParts(zip: ByteArray, maxEntry: Int = MAX_ENTRY, maxTotal: Int = MAX_TOTAL): CameraBundle {
        if (zip.size < 4 || zip[0] != 'P'.code.toByte() || zip[1] != 'K'.code.toByte()) {
            throw IllegalArgumentException("not a zip")
        }
        val parts = ArrayList<Part>()
        val notes = ArrayList<String>()
        var total = 0L
        ZipInputStream(ByteArrayInputStream(zip)).use { z ->
            val buf = ByteArray(16 * 1024)
            while (true) {
                val e = z.nextEntry ?: break
                if (e.isDirectory) continue
                val name = safeName(e.name)
                if (name == null) {
                    notes += "camera: skipped an entry with an unsafe name"
                    continue
                }
                val out = ByteArrayOutputStream()
                var over = false
                while (true) {
                    val n = z.read(buf)
                    if (n < 0) break
                    if (out.size() + n > maxEntry) {
                        over = true
                        break
                    }
                    out.write(buf, 0, n)
                }
                if (over) {
                    notes += "camera: $name is larger than ${maxEntry / 1024} KiB, left out"
                    continue
                }
                if (total + out.size() > maxTotal) {
                    notes += "camera: $name left out, the bundle is over ${maxTotal / 1024 / 1024} MiB"
                    continue
                }
                val text = utf8(out.toByteArray())
                if (text == null) {
                    notes += "camera: $name is not text, left out"
                    continue
                }
                total += out.size()
                parts += Part("camera/$name", text)
            }
        }
        if (parts.isEmpty()) throw IllegalArgumentException("empty bundle")
        return CameraBundle(parts, notes)
    }

    /** Every part through the redaction rules: JSON files by key, everything else as text. */
    fun redact(parts: List<Part>, r: Redaction): List<Part> = parts.map { p ->
        val json = p.name.endsWith(".json") || p.name.endsWith(".jsonl")
        Part(p.name, if (json) r.json(p.text) else r.text(p.text))
    }

    /** Writes [parts] (already redacted) to [out], which it closes. */
    fun write(out: OutputStream, parts: List<Part>, at: Instant) {
        ZipOutputStream(out).use { zip ->
            zip.setLevel(6)
            for (p in parts) {
                val e = ZipEntry(p.name)
                e.time = at.toEpochMilli()
                zip.putNextEntry(e)
                zip.write(p.text.toByteArray())
                zip.closeEntry()
            }
        }
    }

    /**
     * report.json: what the report is, from which app and phone, and its files. [device] and
     * [camera] are `key → value` pairs (blank values dropped).
     */
    fun reportJson(
        kind: ReportKind,
        at: Instant,
        device: List<Pair<String, String?>>,
        camera: List<Pair<String, String?>>,
        files: List<String>,
        notes: List<String>,
    ): String {
        val o = buildJsonObject {
            put("format", FORMAT)
            put("kind", kind.wire)
            put("created", at.toString())
            putJsonObject("app") { device.filter { !it.second.isNullOrBlank() }.forEach { (k, v) -> put(k, v) } }
            putJsonObject("camera") { camera.filter { !it.second.isNullOrBlank() }.forEach { (k, v) -> put(k, v) } }
            putJsonArray("files") { files.forEach { add(JsonPrimitive(it)) } }
            putJsonArray("notes") { notes.forEach { add(JsonPrimitive(it)) } }
        }
        return PRETTY.encodeToString(JsonObject.serializer(), o)
    }

    /**
     * The camera's versions for the issue's Versions field, from `camera/versions.json`: the
     * release, the git revision, the recorder and its firmware, PackTime.
     */
    fun cameraVersions(parts: List<Part>): List<Pair<String, String?>> {
        val text = parts.firstOrNull { it.name == "camera/versions.json" }?.text ?: return emptyList()
        val v = runCatching { Json.parseToJsonElement(text).jsonObject }.getOrNull() ?: return emptyList()
        fun str(o: JsonObject?, k: String): String? = (o?.get(k) as? JsonPrimitive)?.contentOrNull
        val release = v["release"] as? JsonObject
        val boot = v["boot"] as? JsonObject
        val uboot = boot?.get("uboot") as? JsonObject
        return listOf(
            "Camera release" to str(release, "version")?.let { r -> str(release, "counter")?.let { "$r ($it)" } ?: r },
            "Camera git" to str(v, "git_rev"),
            "Recorder" to listOfNotNull(str(v, "recorder"), str(v, "recorder_firmware")).joinToString(" ").ifBlank { null },
            "recorderd MD5" to str(v, "recorderd_md5"),
            "PackTime" to str(uboot, "PackTime"),
        )
    }

    /** Lines of a part, for the excerpt (newest last). */
    fun lines(parts: List<Part>, name: String): List<String> =
        parts.firstOrNull { it.name == name }?.text?.lines()?.filter { it.isNotBlank() } ?: emptyList()

    /** The camera's log parts (current boot last), for the excerpt. */
    fun cameraLogLines(parts: List<Part>): List<String> {
        val current = lines(parts, "camera/logs/current.log")
        if (current.isNotEmpty()) return current
        return parts.filter { it.name.startsWith("camera/logs/") }.sortedBy { it.name }.lastOrNull()
            ?.text?.lines()?.filter { it.isNotBlank() } ?: emptyList()
    }

    /** A zip entry name kept only if it is a plain relative path (no `..`, no absolute path). */
    fun safeName(name: String): String? {
        val n = name.replace('\\', '/')
        if (n.isEmpty() || n.startsWith("/") || n.length > 200) return null
        val segs = n.split('/')
        if (segs.any { it.isEmpty() || it == "." || it == ".." || it.any { c -> c.code < 0x20 } }) return null
        return n
    }

    private fun utf8(b: ByteArray): String? = try {
        StandardCharsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
            .decode(ByteBuffer.wrap(b)).toString()
    } catch (_: CharacterCodingException) {
        null
    }

    private val PRETTY = Json { prettyPrint = true }
}
