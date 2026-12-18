package dtt.a800s.camera

import dtt.a800s.camera.logic.IncidentZip
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.testng.annotations.Test
import java.io.File
import java.security.MessageDigest
import java.time.Instant
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class IncidentZipTest {

    private fun sha(b: ByteArray) = MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

    @Test
    fun storedEntriesWithAnIndexOfHashes() {
        val dir = File.createTempFile("pack", "").apply { delete(); mkdirs() }
        try {
            val clip = File(dir, "EV20261217-101642-000201F.mp4").apply { writeBytes(ByteArray(300_000) { (it % 251).toByte() }) }
            val manifest = """{"format":"dtt-incident-manifest-v1"}""".toByteArray()
            val sig = ByteArray(64) { 7 }
            val zipFile = File(dir, "pack.zip")
            val w = IncidentZip.write(
                zipFile.outputStream(),
                IncidentZip.Info("3f9a1c0e5b7d2468", "a1b2c3d4e5f60718", Instant.parse("2026-12-18T09:00:00Z")),
                listOf(
                    IncidentZip.Entry.file(clip.name, clip),
                    IncidentZip.Entry.bytes("${clip.name}.manifest.json", manifest),
                    IncidentZip.Entry.bytes("${clip.name}.manifest.sig", sig),
                ),
            )
            assertEquals(listOf("incident.json", "README.txt", clip.name, "${clip.name}.manifest.json", "${clip.name}.manifest.sig"), w.names)
            assertEquals(zipFile.length(), w.sizeBytes)
            ZipFile(zipFile).use { z ->
                val entries = z.entries().toList()
                assertEquals(w.names, entries.map { it.name })
                assertTrue(entries.all { it.method == ZipEntry.STORED }, "STORED, so the clip bytes are the signed bytes")
                val packed = z.getInputStream(z.getEntry(clip.name)).readBytes()
                assertTrue(packed.contentEquals(clip.readBytes()))
                val index = Json.parseToJsonElement(z.getInputStream(z.getEntry("incident.json")).readBytes().decodeToString()).jsonObject
                assertEquals("dtt-incident-pack-v1", index["format"]!!.jsonPrimitive.content)
                assertEquals(null, index["simulated"], "a real pack does not say simulated")
                val hashes = index["entries"]!!.jsonArray.associate { e -> e.jsonObject["name"]!!.jsonPrimitive.content to e.jsonObject["sha256"]!!.jsonPrimitive.content }
                assertEquals(sha(clip.readBytes()), hashes[clip.name])
                assertEquals(sha(sig), hashes["${clip.name}.manifest.sig"])
            }
        } finally {
            dir.deleteRecursively()
        }
    }
}
