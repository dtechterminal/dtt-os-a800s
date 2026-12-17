package dtt.a800s.camera.logic

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.ClipCategory
import java.time.DateTimeException
import java.time.LocalDateTime

/**
 * Clip names `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s` (CONTRACTS, API §8.1).
 *
 * Placeholder until dtt-core's parser is reachable through UniFFI; tested against
 * contracts/vectors/clip_names.json so the two cannot drift silently.
 */
object ClipNames {
    private val V1 = Regex("^([A-Z]{2})([0-9]{4})([0-9]{2})([0-9]{2})-([0-9]{2})([0-9]{2})([0-9]{2})-([0-9]{6})([FB])\\.(mp4|MP4|jpg|JPG|ts|TS)$")

    val EXTENSIONS = setOf("mp4", "MP4", "jpg", "JPG", "ts", "TS")

    val TYPE_CATEGORY: Map<String, ClipCategory> = mapOf(
        "NO" to ClipCategory.NORMAL,
        "EV" to ClipCategory.EVENT,
        "MK" to ClipCategory.EVENT,
        "PA" to ClipCategory.PARKING,
        "TL" to ClipCategory.LAPSE,
        "PH" to ClipCategory.PHOTO,
    )

    data class Parsed(
        val type: String,
        val category: ClipCategory?,
        val localTime: LocalDateTime,
        val index: Int,
        val camera: CameraSide,
        val ext: String,
    ) {
        /** `<Category>/<name without camera letter and extension>`; null for an unknown type code. */
        val clipId: String?
            get() = category?.let { "${it.wire}/${stem()}" }

        fun stem(): String = "%s%04d%02d%02d-%02d%02d%02d-%06d".fmt(
            type, localTime.year, localTime.monthValue, localTime.dayOfMonth,
            localTime.hour, localTime.minute, localTime.second, index,
        )
    }

    sealed interface Result {
        data class Valid(val clip: Parsed) : Result
        data class Invalid(val error: String) : Result
    }

    fun parse(name: String): Result {
        val m = V1.matchEntire(name) ?: return Result.Invalid("syntax")
        val g = m.groupValues
        val time = try {
            LocalDateTime.of(g[2].toInt(), g[3].toInt(), g[4].toInt(), g[5].toInt(), g[6].toInt(), g[7].toInt())
        } catch (_: DateTimeException) {
            return Result.Invalid("date")
        }
        val camera = if (g[9] == "F") CameraSide.FRONT else CameraSide.REAR
        return Result.Valid(Parsed(g[1], TYPE_CATEGORY[g[1]], time, g[8].toInt(), camera, g[10]))
    }

    fun format(type: String, localTime: LocalDateTime, index: Int, camera: CameraSide, ext: String): String {
        require(type.length == 2 && type.all { it in 'A'..'Z' }) { "type" }
        require(index in 0..999_999) { "index" }
        require(ext in EXTENSIONS) { "ext" }
        val letter = if (camera == CameraSide.FRONT) 'F' else 'B'
        return "%s%04d%02d%02d-%02d%02d%02d-%06d%c.%s".fmt(
            type, localTime.year, localTime.monthValue, localTime.dayOfMonth,
            localTime.hour, localTime.minute, localTime.second, index, letter, ext,
        )
    }

    /** `<Category>/<Front|Back>/<name>` (API §8.1). */
    fun path(category: ClipCategory, camera: CameraSide, name: String): String =
        "${category.wire}/${if (camera == CameraSide.FRONT) "Front" else "Back"}/$name"
}
