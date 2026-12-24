package dtt.a800s.camera.logic

import java.util.zip.CRC32

/** A pack for the camera's screen (docs/CONTRACTS.md "Language packs"): its language, what it is made for, and its checksum. */
data class LanguagePackRef(val language: String, val styles: String, val id: String)

/** Reads the header of a `DTTLNG01` pack. The camera checks all of it; this only tells packs apart and refuses damaged ones. */
object LanguagePack {
    private const val HEADER = 32
    private val MAGIC = "DTTLNG01".toByteArray()

    fun read(file: ByteArray): LanguagePackRef? {
        if (file.size <= HEADER || !MAGIC.indices.all { file[it] == MAGIC[it] }) return null
        val crc = CRC32().apply {
            update(file, 0, HEADER - 4)
            update(file, HEADER, file.size - HEADER)
        }.value
        if (file.u32(HEADER - 4) != crc) return null
        val code = String(file, 8, 4, Charsets.US_ASCII).trimEnd('\u0000')
        return LanguagePackRef(code, "%08x".fmt(file.u32(12)), "%08x".fmt(crc))
    }

    private fun ByteArray.u32(at: Int): Long = (0..3).sumOf { (this[at + it].toLong() and 0xff) shl (8 * it) }
}
