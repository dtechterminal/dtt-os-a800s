package dtt.a800s.camera.logic

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.i18n.tr

/**
 * Settings the app needs by meaning (the mic toggle on Home, Live and the car). Setting ids are
 * opaque (API §10.1), so the app looks for the known ids in the camera's own schema and writes the
 * value in the form that schema asks for, never a guessed id.
 */
object KnownSettings {
    /**
     * "Record sound": the simulated camera's id first, then the stock recorder's (Phase 1 camweb,
     * `ApkSetMic` with `ON`/`OFF`, camweb/src/settings.rs) and recorderd's (`audio`, a bool,
     * recorderd/src/settings.rs).
     */
    val AUDIO_IDS = listOf("RecordAudio", "ApkSetMic", "audio")

    /** The PATCH values that turn recording sound [on] or off, or null if the camera has no such setting. */
    fun audioPatch(doc: SettingsDoc, on: Boolean): Map<String, String>? {
        val spec = doc.schema.firstOrNull { it.id in AUDIO_IDS } ?: return null
        val value = when (spec.type) {
            SettingType.BOOL -> on.toString()
            SettingType.ENUM -> {
                val want = if (on) listOf("ON", "true", "1") else listOf("OFF", "false", "0")
                spec.options.map { it.value }.firstOrNull { v -> want.any { it.equals(v, ignoreCase = true) } }
            }
            else -> null
        } ?: return null
        return mapOf(spec.id to value)
    }

    /** Turns recording sound on or off through the camera's schema. */
    suspend fun setAudio(repo: CameraRepository, on: Boolean) {
        val patch = audioPatch(repo.settings(), on)
            ?: throw CameraApiException("not_supported", tr("This camera has no sound setting"))
        repo.updateSettings(patch)
    }
}
