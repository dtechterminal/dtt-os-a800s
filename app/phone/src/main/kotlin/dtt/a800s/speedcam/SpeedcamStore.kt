package dtt.a800s.speedcam

import dtt.a800s.camera.SpeedcamLimits
import kotlinx.serialization.json.Json
import java.io.File
import java.io.OutputStream

/**
 * `files/speedcams/`: the camera's document (`speedcams.json.gz`), the phone's gzipped copies of
 * netbus's files (for conditional requests and rebuilding after a suppression-list change), the
 * netbus state, and what was last sent to the camera. Nothing here leaves the phone except the
 * document, to its own camera. Every write goes to a temporary file first, then is renamed.
 */
class SpeedcamStore(private val dir: File, private val maxDocument: Long = SpeedcamLimits.MAX_GZIP_BYTES.toLong()) {
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }
    val documentFile = File(dir, "speedcams.json.gz")
    val attributionFile = File(dir, "netbus-attribution.json")
    private val stateFile = File(dir, "state.json")
    private val sentFile = File(dir, "sent.json")
    private val voiceFile = File(dir, "voice.json")

    fun layerFile(layer: String) = File(dir, "netbus-$layer.json.gz").also { dir.mkdirs() }
    fun partFile(layer: String) = File(dir, "netbus-$layer.json.gz.part").also { dir.mkdirs() }

    fun readState(): NetbusState = read(stateFile, NetbusState.serializer()) ?: NetbusState()
    fun writeState(s: NetbusState) = write(stateFile) { it.write(json.encodeToString(NetbusState.serializer(), s).toByteArray()) }

    fun readSent(): SentRecord? = read(sentFile, SentRecord.serializer())
    fun writeSent(r: SentRecord) = write(sentFile) { it.write(json.encodeToString(SentRecord.serializer(), r).toByteArray()) }

    fun readVoiceChoice(): VoiceChoiceRecord? = read(voiceFile, VoiceChoiceRecord.serializer())
    fun writeVoiceChoice(r: VoiceChoiceRecord) = write(voiceFile) { it.write(json.encodeToString(VoiceChoiceRecord.serializer(), r).toByteArray()) }

    fun hasDocument() = documentFile.isFile && documentFile.length() > 0
    fun document(): ByteArray? = documentFile.takeIf { hasDocument() }?.readBytes()
    /** Replaces the document; one too large for the camera is refused and the old one stays. */
    fun writeDocument(block: (OutputStream) -> Unit) = write(documentFile, maxDocument, block)
    fun writeAttribution(bytes: ByteArray) = write(attributionFile) { it.write(bytes) }

    /** Moves a finished download over the copy it replaces. */
    fun commit(part: File, to: File) {
        if (!part.renameTo(to)) {
            part.copyTo(to, overwrite = true)
            part.delete()
        }
    }

    private fun <T> read(f: File, s: kotlinx.serialization.KSerializer<T>): T? =
        runCatching { if (f.isFile) json.decodeFromString(s, f.readText()) else null }.getOrNull()

    private fun write(f: File, max: Long = Long.MAX_VALUE, block: (OutputStream) -> Unit) {
        dir.mkdirs()
        val tmp = File(dir, f.name + ".tmp")
        try {
            tmp.outputStream().use(block)
            check(tmp.length() <= max) { "the list is over ${max / 1_000_000} MB gzipped" }
            if (!tmp.renameTo(f)) {
                tmp.copyTo(f, overwrite = true)
            }
        } finally {
            tmp.delete()
        }
    }
}

/** The alert voice's language the owner picked (Settings › Speed cameras › Alert voice). */
@kotlinx.serialization.Serializable
data class VoiceChoiceRecord(val language: String = SpeedcamVoices.DEFAULT)

/** The list and alert voice this phone last sent to its camera, and when. */
@kotlinx.serialization.Serializable
data class SentRecord(val version: String? = null, val atMs: Long? = null)
