package dtt.a800s.camera.logic

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.SettingSpec
import dtt.a800s.i18n.tr

/**
 * The "On the video" settings group, as on the camera's own screen (shell: Camera › More › On the
 * video): Logo, Speed, Place: what the recorder burns into the clips. The camera's schema has them
 * as camweb's `watermark`, `SpeedStamp` and `GpsStamp`; the camera's other on-video settings
 * (its schema group `Watermark`: speed unit, date format) follow them in the group.
 *
 * The stock recorder reads the logo only when it starts, and nothing restarts it within a boot
 * (CAMERA-ISSUES R4). Whether it redraws the stamps before then is not verified, so like the
 * camera's screen the app says all three apply at the next camera start.
 */
object OnTheVideo {
    const val GROUP = "On the video"
    val NEXT_START: String get() = tr("Applies at next camera start")

    const val LOGO = "watermark"
    const val SPEED = "SpeedStamp"
    const val PLACE = "GpsStamp"

    /** The camera screen's order. */
    private val ROWS = listOf(LOGO, SPEED, PLACE)

    /** A row's name and what it burns in, in the camera screen's words. */
    private fun words(id: String): Pair<String, String> = when (id) {
        LOGO -> tr("Logo") to tr("DTT OS mark in the corner")
        SPEED -> tr("Speed") to tr("Your speed")
        else -> tr("Place") to tr("Where you were (GPS position)")
    }

    /** Schema groups that hold the camera's other on-video settings. */
    private val GROUPS = setOf("Watermark", GROUP)

    fun isOnVideo(spec: SettingSpec) = spec.id in ROWS || GROUPS.any { it.equals(spec.group, ignoreCase = true) }

    /** Whether a change to [id] takes effect only at the next camera start (or the camera says so). */
    fun appliesAtNextStart(id: String, applied: ApplyMode?) = applied == ApplyMode.RESTART || id in ROWS

    /**
     * The schema's groups in the camera's order, with the on-video settings taken out of theirs
     * and shown as one [GROUP] where the first of them was: Logo, Speed, Place (those the camera
     * has, relabelled as on its screen), then the rest in schema order. Empty groups go.
     */
    fun regroup(schema: List<SettingSpec>): List<Pair<String, List<SettingSpec>>> {
        val video = schema.filter(::isOnVideo)
        if (video.isEmpty()) return schema.groupBy { it.group }.toList()
        val rows = ROWS.mapNotNull { id -> video.firstOrNull { it.id == id }?.let(::relabel) } +
            video.filter { it.id !in ROWS }
        val out = mutableListOf<Pair<String, List<SettingSpec>>>()
        var placed = false
        for (spec in schema) {
            if (isOnVideo(spec)) {
                if (!placed) out += GROUP to rows
                placed = true
                continue
            }
            val i = out.indexOfFirst { it.first == spec.group }
            if (i < 0) out += spec.group to listOf(spec) else out[i] = spec.group to (out[i].second + spec)
        }
        return out
    }

    private fun relabel(spec: SettingSpec): SettingSpec {
        val (label, what) = words(spec.id)
        return spec.copy(group = GROUP, label = label, help = "$what · $NEXT_START")
    }
}
