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
 * The voice packs this app carries (UI-13): `assets/voice/<lang>.dttvoice`, made by
 * `voicegen pack`. Built-in English is on the camera, so it is not among them.
 */
class CarriedVoices(private val assets: AssetManager) : VoiceSource {
    private val mutex = Mutex()
    private var cache: List<Pair<VoicePackRef, String>>? = null

    private suspend fun index(): List<Pair<VoicePackRef, String>> = mutex.withLock {
        cache ?: withContext(Dispatchers.IO) {
            assets.list(DIR).orEmpty().filter { it.endsWith(".dttvoice") }.sorted().mapNotNull { name ->
                val path = "$DIR/$name"
                VoicePacks.read(assets.open(path).use { it.readBytes() })?.let { it to path }
            }
        }.also { cache = it }
    }

    override suspend fun packs(): List<VoicePackRef> = index().map { it.first }

    override suspend fun bytes(id: String): ByteArray? {
        val path = index().firstOrNull { it.first.id == id }?.second ?: return null
        return withContext(Dispatchers.IO) { assets.open(path).use { it.readBytes() } }
    }

    private companion object {
        const val DIR = "voice"
    }
}
