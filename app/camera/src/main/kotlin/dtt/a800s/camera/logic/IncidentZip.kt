package dtt.a800s.camera.logic

import java.io.File
import java.io.FilterOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest
import java.time.Instant
import java.util.zip.CRC32
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

/**
 * The Incident pack ZIP (API §9.3), written the same way by every [dtt.a800s.camera.CameraRepository]:
 * `incident.json` (an index with the SHA-256 of every other entry), `README.txt`, then the clip
 * files with their `<name>.manifest.json` and `<name>.manifest.sig`. Every entry is STORED, so the
 * clip bytes inside the ZIP are the bytes the manifest signs. Files are streamed, never held in memory.
 */
object IncidentZip {
    const val FORMAT = "dtt-incident-pack-v1"
    const val INDEX = "incident.json"
    const val README = "README.txt"

    /** One entry: its name in the ZIP, its size, and how to read it (called twice: digest, then write). */
    class Entry(val name: String, val size: Long, val open: () -> InputStream) {
        companion object {
            fun bytes(name: String, b: ByteArray) = Entry(name, b.size.toLong()) { b.inputStream() }
            fun file(name: String, f: File) = Entry(name, f.length()) { f.inputStream() }
        }
    }

    /** What the index says about the pack. [simulated] marks packs from the fake camera ("not evidence"). */
    class Info(val cameraId: String, val deviceKeyId: String, val createdAt: Instant, val simulated: Boolean = false)

    class Written(val names: List<String>, val sizeBytes: Long)

    private class Digested(val entry: Entry, val crc: Long, val sha256: String)

    /** Writes the pack to [out] (which it closes) and returns the entry names in order and the ZIP size. */
    fun write(out: OutputStream, info: Info, body: List<Entry>): Written {
        val digested = body.map(::digest)
        val head = listOf(
            Entry.bytes(INDEX, index(info, digested.map { it.entry.name to it.sha256 })),
            Entry.bytes(README, readme(info.simulated)),
        ).map(::digest)
        val all = head + digested
        var size = 0L
        val counting = object : FilterOutputStream(out) {
            override fun write(b: Int) { size++; out.write(b) }
            override fun write(b: ByteArray, off: Int, len: Int) { size += len; out.write(b, off, len) }
        }
        ZipOutputStream(counting).use { zip ->
            val buf = ByteArray(64 * 1024)
            for (d in all) {
                val e = ZipEntry(d.entry.name)
                e.method = ZipEntry.STORED
                e.size = d.entry.size
                e.compressedSize = d.entry.size
                e.crc = d.crc
                zip.putNextEntry(e)
                d.entry.open().use { input ->
                    while (true) {
                        val n = input.read(buf)
                        if (n < 0) break
                        zip.write(buf, 0, n)
                    }
                }
                zip.closeEntry()
            }
        }
        return Written(all.map { it.entry.name }, size)
    }

    /** `incident.json`: format, camera, device key id, creation time and each entry's SHA-256. */
    fun index(info: Info, entries: List<Pair<String, String>>): ByteArray = buildString {
        append("{\"format\":\"").append(FORMAT).append('"')
        if (info.simulated) append(",\"simulated\":true")
        append(",\"camera_id\":").append(json(info.cameraId))
        append(",\"device_key_id\":").append(json(info.deviceKeyId))
        append(",\"created_at\":").append(json(info.createdAt.toString()))
        append(",\"entries\":[")
        append(entries.joinToString(",") { (n, h) -> "{\"name\":${json(n)},\"sha256\":\"$h\"}" })
        append("]}")
    }.toByteArray()

    private fun readme(simulated: Boolean): ByteArray = (
        if (simulated) {
            "Simulated Incident pack from the DTT app's fake camera. Not evidence.\n" +
                "Real packs: check each file with sha256sum against incident.json, and each manifest's Ed25519 signature with the device key.\n"
        } else {
            "DTT Incident pack (API v1 §9.3). Each clip file comes with the manifest the camera signed\n" +
                "while recording (<name>.manifest.json) and its Ed25519 signature (<name>.manifest.sig).\n" +
                "Check each file with sha256sum against incident.json, the manifest's signature with the\n" +
                "camera's device key (its id is in incident.json), and the file against the manifest's hashes.\n" +
                "The phone checked all of this before writing the pack.\n"
        }
        ).toByteArray()

    private fun digest(e: Entry): Digested {
        val crc = CRC32()
        val sha = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(64 * 1024)
        var n = 0L
        e.open().use { input ->
            while (true) {
                val r = input.read(buf)
                if (r < 0) break
                crc.update(buf, 0, r)
                sha.update(buf, 0, r)
                n += r
            }
        }
        check(n == e.size) { "${e.name} changed while packing ($n of ${e.size} bytes)" }
        return Digested(e, crc.value, sha.digest().joinToString("") { "%02x".fmt(it.toInt() and 0xff) })
    }

    private fun json(s: String): String = buildString {
        append('"')
        for (c in s) when {
            c == '"' -> append("\\\"")
            c == '\\' -> append("\\\\")
            c < ' ' -> append("\\u%04x".fmt(c.code))
            else -> append(c)
        }
        append('"')
    }
}
