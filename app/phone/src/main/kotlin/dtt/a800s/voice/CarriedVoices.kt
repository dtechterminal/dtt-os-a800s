package dtt.a800s.voice

import android.content.res.AssetManager
import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.camera.logic.VoicePacks
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** Where the app's voice packs come from: assets in the app, fixed lists in tests. */
interface VoiceSource {
    suspend fun packs(): List<VoicePackRef>
    suspend fun bytes(id: String): ByteArray?
}

/**
 * The voice packs this app carries in one assets folder, made by `voicegen pack`:
 * - [VOICE] (UI-13): `assets/voice/<lang>.dttvoice`. Built-in English is on the camera, so it is
 *   not among them.
 * - [SPEEDCAM] (API §18.2): `assets/speedcam/speedcam-<lang>.dttvoice`, the speed-camera alert
 *   voices, English among them (none is in the firmware).
 */
class CarriedVoices(private val assets: AssetManager, private val dir: String = VOICE) : VoiceSource {
    private val mutex = Mutex()
    private var cache: List<Pair<VoicePackRef, String>>? = null

    private suspend fun index(): List<Pair<VoicePackRef, String>> = mutex.withLock {
        cache ?: withContext(Dispatchers.IO) {
            assets.list(dir).orEmpty().filter { it.endsWith(".dttvoice") }.sorted().mapNotNull { name ->
                val path = "$dir/$name"
                VoicePacks.read(assets.open(path).use { it.readBytes() })?.let { it to path }
            }
        }.also { cache = it }
    }

    override suspend fun packs(): List<VoicePackRef> = index().map { it.first }

    override suspend fun bytes(id: String): ByteArray? {
        val path = index().firstOrNull { it.first.id == id }?.second ?: return null
        return withContext(Dispatchers.IO) { assets.open(path).use { it.readBytes() } }
    }

    companion object {
        const val VOICE = "voice"
        const val SPEEDCAM = "speedcam"
    }
}
