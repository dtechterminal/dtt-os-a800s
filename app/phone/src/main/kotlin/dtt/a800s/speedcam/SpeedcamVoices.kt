package dtt.a800s.speedcam

import dtt.a800s.camera.logic.VoicePackRef
import dtt.a800s.i18n.tr

/**
 * The speed-camera alert voices the app carries (`assets/speedcam/speedcam-<lang>.dttvoice`,
 * API §18.2) and which one goes to the camera. The owner picks a language; English until then.
 */
object SpeedcamVoices {
    const val DEFAULT = "en"

    /** The carried pack for [language]; English when there is none for it (an app without that pack); else the first. */
    fun pick(carried: List<VoicePackRef>, language: String): VoicePackRef? =
        carried.firstOrNull { it.language == language } ?: carried.firstOrNull { it.language == DEFAULT } ?: carried.firstOrNull()

    /** The choices in the order shown: English first, then by language code. */
    fun ordered(carried: List<VoicePackRef>): List<VoicePackRef> =
        carried.distinctBy { it.language }.sortedWith(compareBy({ it.language != DEFAULT }, { it.language }))

    /** The language in English words: "Hindi" for `hi`. */
    fun languageName(code: String): String = when (code) {
        "en" -> tr("English")
        "hi" -> tr("Hindi")
        else -> code
    }

    /** "Hindi · Kokoro Alpha" for the label "हिन्दी · Kokoro Alpha": the pack's label with the language in English. */
    fun englishLabel(pack: VoicePackRef): String {
        val voice = pack.label.substringAfter(" · ", "").trim()
        return if (voice.isEmpty()) languageName(pack.language) else "${languageName(pack.language)} · $voice"
    }
}
