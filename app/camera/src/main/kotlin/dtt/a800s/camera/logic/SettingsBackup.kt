package dtt.a800s.camera.logic

import dtt.a800s.camera.SettingSpec
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.SettingsDoc
import java.time.Instant
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

/**
 * The camera's settings as the phone last saw them, to bring them back after a factory reset, the
 * original firmware, or on another camera. Never a secret: no Wi-Fi name or password, no key.
 */
data class SettingsBackup(
    /** The camera they are from. It is a new one after a factory reset or erased flash. */
    val cameraId: String,
    val at: Instant,
    val values: Map<String, String>,
    /** The start picture this phone keeps a copy of ([StartPictureFile.id]). */
    val pictureId: String? = null,
) {
    /** What to send so that a camera with [now] has these settings again: only what it has too, takes, and has set otherwise. */
    fun missingFrom(now: SettingsDoc): Map<String, String> =
        now.schema.filter { keeps(it) && now.values[it.id] != null }
            .mapNotNull { s -> values[s.id]?.takeIf { it != now.values[s.id] && takes(s, it) }?.let { s.id to it } }.toMap()

    fun encode(): String = buildJsonObject {
        put("v", 1)
        put("camera_id", cameraId)
        put("at", at.toString())
        putJsonObject("values") { values.forEach { (k, v) -> put(k, v) } }
        pictureId?.let { put("picture", it) }
    }.toString()

    companion object {
        /** Whether a setting is kept: free text can hold a network's name or password, so none is. */
        fun keeps(s: SettingSpec): Boolean =
            s.type in setOf(SettingType.BOOL, SettingType.ENUM, SettingType.INT) && SECRET.none { it in s.id.lowercase() }

        private val SECRET = listOf("pass", "ssid", "secret", "token", "key_")

        fun of(cameraId: String, doc: SettingsDoc, at: Instant, pictureId: String?) =
            SettingsBackup(cameraId, at, doc.schema.filter(::keeps).mapNotNull { s -> doc.values[s.id]?.let { s.id to it } }.toMap(), pictureId)

        private fun takes(s: SettingSpec, v: String): Boolean = when (s.type) {
            SettingType.BOOL -> v == "true" || v == "false"
            SettingType.ENUM -> s.options.any { it.value == v }
            SettingType.INT -> v.toIntOrNull()?.let { n -> (s.min == null || n >= s.min) && (s.max == null || n <= s.max) } == true
            else -> false
        }

        fun decode(text: String): SettingsBackup? = runCatching {
            val o = Json.parseToJsonElement(text).jsonObject
            if (o.text("v") != "1") return null
            SettingsBackup(
                o.text("camera_id")!!, Instant.parse(o.text("at")!!),
                o.getValue("values").jsonObject.mapValues { it.value.jsonPrimitive.content }, o.text("picture"),
            )
        }.getOrNull()

        private fun JsonObject.text(k: String): String? = (this[k] as? JsonPrimitive)?.contentOrNull
    }
}
