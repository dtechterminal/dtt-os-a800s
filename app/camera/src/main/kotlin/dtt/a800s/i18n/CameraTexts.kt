package dtt.a800s.i18n

import dtt.a800s.camera.SettingSpec

/**
 * The spec with the camera's words in the user's language, for showing only: what a setting is
 * (its icon, its page) is decided from the camera's English. A help text of several notes joined
 * with " · " is translated note by note.
 */
fun SettingSpec.translated(): SettingSpec =
    if (I18n.lang == "en") this
    else copy(
        group = trOf(group),
        label = trOf(label),
        help = help?.split(" · ")?.joinToString(" · ") { trOf(it) },
        options = options.map { it.copy(label = trOf(it.label)) },
    )

/** An error's words, "code: sentence" as [dtt.a800s.camera.CameraApiException] makes them: the sentence in the user's language, the code as it is. */
fun trError(message: String): String {
    val code = message.substringBefore(": ", "")
    return if (code.isNotEmpty() && code.all { it in 'a'..'z' || it == '_' }) "$code: ${trOf(message.substringAfter(": "))}" else trOf(message)
}
