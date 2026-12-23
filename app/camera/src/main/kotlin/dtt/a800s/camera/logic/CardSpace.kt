package dtt.a800s.camera.logic

import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.FilesSummary
import dtt.a800s.camera.SettingSpec

/**
 * The owner's shares of the card (docs/API.md §10.1 "Card space"): how much event and parking clips
 * may take and what happens when that is full. Only recorderd has these settings; with the
 * camera's original recorder the ids are not in the schema.
 */
object CardSpace {
    enum class Kind(val category: ClipCategory, val percentId: String, val fullId: String) {
        EVENT(ClipCategory.EVENT, "card_event_percent", "card_event_full"),
        PARKING(ClipCategory.PARKING, "card_parking_percent", "card_parking_full"),
    }

    const val OVERWRITE = "overwrite"
    const val KEEP = "keep"

    /** The most the two shares may take together (recorderd refuses more). */
    const val MAX_SUM = 80

    fun owns(id: String): Boolean = Kind.entries.any { id == it.percentId || id == it.fullId }

    /** Whether the camera has these settings. */
    fun offered(schema: List<SettingSpec>): Boolean = Kind.entries.all { k -> schema.any { it.id == k.percentId } && schema.any { it.id == k.fullId } }

    /** What one kind takes. [shareBytes]: null without a share of its own. */
    data class Use(val clips: Int, val bytes: Long, val shareBytes: Long?) {
        val freeBytes: Long? get() = shareBytes?.let { maxOf(0, it - bytes) }
    }

    fun percent(kind: Kind, values: Map<String, String>): Int = values[kind.percentId]?.toIntOrNull() ?: 0

    fun use(category: ClipCategory, files: List<FilesSummary>, cardBytes: Long, values: Map<String, String> = emptyMap()): Use {
        val here = files.filter { it.category == category }
        val percent = Kind.entries.firstOrNull { it.category == category }?.let { percent(it, values) } ?: 0
        // A clip is one file for each camera.
        return Use(here.maxOfOrNull { it.count } ?: 0, here.sumOf { it.bytes + it.lowBytes }, if (percent > 0) cardBytes / 100 * percent else null)
    }

    /** Whether the camera would take [value] for [id] next to the other values it has. */
    fun allowed(id: String, value: String, values: Map<String, String>): Boolean {
        val now = values + (id to value)
        val event = percent(Kind.EVENT, now)
        val parking = percent(Kind.PARKING, now)
        // Kept parking clips and event clips without a limit would fill the card between them.
        return event + parking <= MAX_SUM && !(parking > 0 && now[Kind.PARKING.fullId] == KEEP && event == 0)
    }

    /** Whether [value] for [id] makes the camera delete clips of [kind] it has now, soon after. */
    fun deletes(kind: Kind, id: String, value: String, values: Map<String, String>, files: List<FilesSummary>, cardBytes: Long): Boolean {
        val now = values + (id to value)
        val u = use(kind.category, files, cardBytes, now)
        return now[kind.fullId] == OVERWRITE && u.shareBytes != null && u.bytes > u.shareBytes
    }
}
