package dtt.a800s.speedcam

import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.i18n.I18n
import dtt.a800s.i18n.tr

/**
 * The speed-camera alert voices the app carries (`assets/speedcam/speedcam-<lang>.dttvoice`,
 * API §18.2) and which one goes to the camera: the app's language until the owner picks one,
 * English when there is no voice for it.
 */
object SpeedcamVoices {
    const val DEFAULT = "en"

    /** The carried pack for [language]; English when there is none for it (an app without that pack); else the first. */
    fun pick(carried: List<VoicePackRef>, language: String): VoicePackRef? =
        carried.firstOrNull { it.language == language } ?: carried.firstOrNull { it.language == DEFAULT } ?: carried.firstOrNull()

    /** The choices in the order shown: the app's language list's ([I18n.LANGUAGES]), English first. */
    fun ordered(carried: List<VoicePackRef>): List<VoicePackRef> {
        val order = I18n.LANGUAGES.map { it.first }
        return carried.distinctBy { it.language }
            .sortedWith(compareBy({ v -> order.indexOf(v.language).let { if (it < 0) order.size else it } }, { it.language }))
    }

    /** The language in the app's words: "Hindi" for `hi`. */
    fun languageName(code: String): String = when (code) {
        "en" -> tr("English")
        "hi" -> tr("Hindi")
        "es" -> tr("Spanish")
        "pt" -> tr("Portuguese")
        "ru" -> tr("Russian")
        "tr" -> tr("Turkish")
        "pl" -> tr("Polish")
        "fa" -> tr("Persian")
        else -> code
    }

    /** "Hindi · Kokoro Alpha" for the label "हिन्दी · Kokoro Alpha": the pack's label with the language in the app's words. */
    fun englishLabel(pack: VoicePackRef): String {
        val voice = pack.label.substringAfter(" · ", "").trim()
        return if (voice.isEmpty()) languageName(pack.language) else "${languageName(pack.language)} · $voice"
    }
}
