package dtt.a800s.camera.logic

import dtt.a800s.camera.VoiceStatus
import java.security.MessageDigest

/** A voice pack the app carries (API §10.6, `dtt_core::voicepack`): its id and what it is. */
data class VoicePackRef(val id: String, val language: String, val label: String)

/**
 * Reads what the app needs from a `DTTVOX01` pack: language and label from the JSON header, and
 * the id (SHA-256 of the file). The camera checks every clip on upload; this only has to tell
 * packs apart and refuse files that are plainly not packs.
 */
object VoicePacks {
    private val MAGIC = "DTTVOX01".toByteArray(Charsets.US_ASCII)
    private const val MAX_HEADER = 64 * 1024
    private val LANGUAGE = Regex("\"language\"\\s*:\\s*\"([a-z]{2,3})\"")
    private val LABEL = Regex("\"label\"\\s*:\\s*\"((?:[^\"\\\\]|\\\\.)*)\"")

    fun read(file: ByteArray): VoicePackRef? {
        if (file.size < 12 || !file.copyOfRange(0, 8).contentEquals(MAGIC)) return null
        val len = (file[8].toInt() and 0xff) or ((file[9].toInt() and 0xff) shl 8) or
            ((file[10].toInt() and 0xff) shl 16) or ((file[11].toInt() and 0xff) shl 24)
        if (len !in 2..MAX_HEADER || 12 + len > file.size) return null
        val header = String(file, 12, len, Charsets.UTF_8)
        val language = LANGUAGE.find(header)?.groupValues?.get(1) ?: return null
        val label = LABEL.find(header)?.groupValues?.get(1)?.let(::unescape) ?: return null
        return VoicePackRef(sha256(file), language, label)
    }

    fun sha256(b: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

    private fun unescape(s: String): String = buildString {
        var i = 0
        while (i < s.length) {
            val c = s[i]
            if (c == '\\' && i + 1 < s.length) {
                when (val n = s[i + 1]) {
                    'u' -> if (i + 5 < s.length) { append(s.substring(i + 2, i + 6).toInt(16).toChar()); i += 4 }
                    'n' -> append('\n')
                    't' -> append('\t')
                    else -> append(n)
                }
                i += 2
            } else {
                append(c); i++
            }
        }
    }
}

/** What to do so the camera speaks the voice the owner wants. */
sealed interface VoiceAction {
    data object None : VoiceAction
    data object UseBuiltin : VoiceAction
    data class Install(val pack: VoicePackRef) : VoiceAction
}

/**
 * UI-13. Following the app (the default): the app's language picks the voice; English, or any
 * language the app carries no pack for, is the camera's built-in voice. A voice picked by hand
 * ([chosenId]: a pack id, or [BUILTIN]) is kept until the owner switches following back on.
 */
object VoiceChoice {
    const val BUILTIN = "builtin"

    fun target(appLanguage: String, follow: Boolean, chosenId: String?, status: VoiceStatus, carried: List<VoicePackRef>): VoicePackRef? {
        if (!follow) {
            return if (chosenId == null || chosenId == BUILTIN) null else carried.firstOrNull { it.id == chosenId }
        }
        if (appLanguage == status.builtin.language) return null
        return carried.firstOrNull { it.language == appLanguage }
    }

    fun decide(appLanguage: String, follow: Boolean, chosenId: String?, status: VoiceStatus, carried: List<VoicePackRef>): VoiceAction {
        // A hand-picked pack this app version no longer carries: leave the camera as it is.
        if (!follow && chosenId != null && chosenId != BUILTIN && carried.none { it.id == chosenId }) return VoiceAction.None
        val want = target(appLanguage, follow, chosenId, status, carried)
        return when {
            want == null && status.active.builtin -> VoiceAction.None
            want == null -> VoiceAction.UseBuiltin
            status.active.id == want.id -> VoiceAction.None
            else -> VoiceAction.Install(want)
        }
    }
}
