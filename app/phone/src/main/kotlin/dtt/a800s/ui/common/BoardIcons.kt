package dtt.a800s.ui.common

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

/**
 * Every stroke icon of the Draft 3 phone boards (design/canvas/<Board>.dc.html), path for path: 24-unit
 * grid, round 2-unit strokes unless noted. Generated from the boards; the settings cog stays
 * [DttIcons.Settings] (the board's glyph read as a sun).
 */
object BoardIcons {
    /** [mirror]: turned round in a right-to-left language, for what points along the text. */
    private fun icon(name: String, vararg paths: String, width: Float = 2f, mirror: Boolean = false): ImageVector =
        ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f, autoMirror = mirror).apply {
            for (p in paths) {
                addPath(
                    pathData = addPathNodes(p), fill = null, stroke = SolidColor(Color.Black),
                    strokeLineWidth = width, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round,
                )
            }
        }.build()

    private fun circle(cx: Float, cy: Float, r: Float) = "M${cx - r},${cy}a$r,$r 0 1,0 ${2 * r},0a$r,$r 0 1,0 ${-2 * r},0"

    private fun rrect(x: Float, y: Float, w: Float, h: Float, r: Float) =
        if (r == 0f) "M$x,${y}h${w}v${h}h${-w}z"
        else "M${x + r},${y}h${w - 2 * r}a$r,$r 0 0 1 $r,${r}v${h - 2 * r}a$r,$r 0 0 1 ${-r},${r}h${-(w - 2 * r)}a$r,$r 0 0 1 ${-r},${-r}v${-(h - 2 * r)}a$r,$r 0 0 1 $r,${-r}z"

    val Shield = icon("shield", "M12 3l7 3v5c0 5-3.5 8-7 10-3.5-2-7-5-7-10V6zM9 12l2 2 4-4")
    val Monitor = icon("monitor", rrect(3f, 4f, 18f, 12f, 2.5f), "M9 20h6M12 16v4")
    val Car = icon("car", "M5 15l1.5-5h11L19 15M4 15h16v4H4zM7 19v1.5M17 19v1.5M7.5 17h.01M16.5 17h.01")
    val Link = icon("link", "M10 14a4 4 0 0 0 6 0l3-3a4 4 0 0 0-6-6l-1 1M14 10a4 4 0 0 0-6 0l-3 3a4 4 0 0 0 6 6l1-1")
    val Play = icon("play", "M8 5.5v13l10.5-6.5z")
    val Pause = icon("pause", "M8.5 5.5v13M15.5 5.5v13")
    val SkipPrevious = icon("skip_previous", "M18 5.5v13l-9.5-6.5zM6 5.5v13")
    val SkipNext = icon("skip_next", "M6 5.5v13l9.5-6.5zM18 5.5v13")
    val Videocam = icon("videocam", rrect(3f, 6f, 13f, 12f, 2.5f), "M16 10l5-3v10l-5-3")
    val Back = icon("back", "M19 12H5M11 6l-6 6 6 6", mirror = true)
    val Check = icon("check", "M5 12.5l4.5 4.5L19 7.5")
    val Wifi = icon("wifi", "M3 9a13 13 0 0 1 18 0M6 12.5a9 9 0 0 1 12 0M9 16a5 5 0 0 1 6 0M12 19.5h.01")
    val Nas = icon("nas", rrect(4f, 4f, 16f, 7f, 2f), rrect(4f, 13f, 16f, 7f, 2f), "M8 7.5h.01M8 16.5h.01")
    val Clock = icon("clock", circle(12f, 12f, 9f), "M12 7v5l3 2", width = 2.2f)
    val Photo = icon("photo", "M4 8h3l2-3h6l2 3h3v11H4z", circle(12f, 13f, 3.5f))
    val Lock = icon("lock", rrect(5f, 11f, 14f, 9f, 2f), "M8 11V8a4 4 0 0 1 8 0v3")
    val Mic = icon("mic", rrect(9f, 3f, 6f, 11f, 3f), "M5 11a7 7 0 0 0 14 0M12 18v3")
    val MicOff = icon("micoff", rrect(9f, 3f, 6f, 11f, 3f), "M5 11a7 7 0 0 0 14 0M12 18v3M4 3l16 18")
    val Storage = icon("storage", "M6 3h9l4 4v14H6zM9 7v3M12 7v3M15 8v2")
    val Heat = icon("heat", "M10 14V5a2 2 0 0 1 4 0v9a4 4 0 1 1-4 0z", "M12 9v8")
    val Target = icon("target", circle(12f, 12f, 7f), circle(12f, 12f, 2f), "M12 2v3M12 19v3M2 12h3M19 12h3")
    val Parking = icon("parking", rrect(4f, 4f, 16f, 16f, 4f), "M10 16V8h3a2.5 2.5 0 0 1 0 5h-3")
    val PhoneUpdate = icon("phoneupdate", rrect(7f, 2f, 10f, 20f, 2.5f), "M12 7v7M9.5 11.5L12 14l2.5-2.5")
    val ChevronRight = icon("chevronright", "M9 6l6 6-6 6", mirror = true)
    val Clips = icon("clips", rrect(7f, 3f, 14f, 14f, 2.5f), "M3 7v12a2 2 0 0 0 2 2h12M12 7.5v5l4-2.5z")
    val Route = icon("route", circle(6f, 18f, 2f), circle(18f, 6f, 2f), "M8 18h6a3 3 0 0 0 0-6h-4a3 3 0 0 1 0-6h6")
    val Bolt = icon("bolt", "M13 2L5 13h6l-1 9 8-11h-6z", width = 2.4f)
    val ChevronDown = icon("chevrondown", "M6 9l6 6 6-6")
    val Swap = icon("swap", "M4 8h14M15 5l3 3-3 3M20 16H6M9 13l-3 3 3 3")
    val Language = icon("language", circle(12f, 12f, 9f), "M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18")
    val Search = icon("search", circle(11f, 11f, 6f), "M20 20l-4.5-4.5")
    val Download = icon("download", "M12 4v11M7.5 10.5L12 15l4.5-4.5M5 20h14")
    val Share = icon("share", circle(6f, 12f, 2.3f), circle(17f, 6f, 2.3f), circle(17f, 18f, 2.3f), "M8 11l7-4M8 13l7 4")
    val Delete = icon("delete", "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5")
    val Close = icon("close", "M6 6l12 12M18 6L6 18")
    val More = icon("more", "M12 5h.01M12 12h.01M12 19h.01", width = 3f)
    val Trim = icon("trim", circle(6f, 7f, 2.5f), circle(6f, 17f, 2.5f), "M8 8.5L20 18M8 15.5L20 6")
    val Unlock = icon("unlock", rrect(5f, 11f, 14f, 9f, 2f), "M8 11V8a4 4 0 0 1 7.6-1.8")
    val Calendar = icon("calendar", rrect(4f, 5f, 16f, 15f, 2.5f), "M4 10h16M8 3v4M16 3v4")
    val Navigate = icon("navigate", "M3 12l18-8-6 17-3-7z")
    val Gauge = icon("gauge", "M4 17a8 8 0 1 1 16 0M12 17l4-6")
    val Battery = icon("battery", rrect(3f, 8f, 16f, 8f, 2f), "M21.5 11v2M7 12h5")
    val Chip = icon("chip", rrect(6f, 6f, 12f, 12f, 2f), "M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4")
    val Logs = icon("logs", "M7 3h7l4 4v14H7zM14 3v4h4M10 12h5M10 16h5")
    val Upload = icon("upload", "M12 15V4M7.5 8.5L12 4l4.5 4.5M5 20h14")
    val Timer = icon("timer", circle(12f, 13f, 7f), "M12 13V9M10 2h4")
    val History = icon("history", "M4 12a8 8 0 1 0 2.5-5.8M4 4v4h4M12 8v4l3 2")
    val Tiles = icon("tiles", rrect(4f, 4f, 6f, 6f, 1.5f), rrect(14f, 4f, 6f, 6f, 1.5f), rrect(4f, 14f, 6f, 6f, 1.5f), rrect(14f, 14f, 6f, 6f, 1.5f))
    val Timeline = icon("timeline", "M7 3v18", circle(7f, 7f, 1.6f), circle(7f, 16f, 1.6f), "M12 7h8M12 16h8")
    val Terminal = icon("terminal", rrect(3f, 5f, 18f, 14f, 2.5f), "M7 10l3 2-3 2M12 15h4")
    val Eye = icon("eye", "M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z", circle(12f, 12f, 3f))

    /** The Live board's record button: a filled rounded square. */
    val Stop: ImageVector = ImageVector.Builder("stop", 24.dp, 24.dp, 24f, 24f).apply {
        addPath(pathData = addPathNodes(rrect(6.5f, 6.5f, 11f, 11f, 2.5f)), fill = SolidColor(Color.Black))
    }.build()

    /** Filled round dot (record). */
    val Record: ImageVector = ImageVector.Builder("record", 24.dp, 24.dp, 24f, 24f).apply {
        addPath(pathData = addPathNodes(circle(12f, 12f, 6f)), fill = SolidColor(Color.Black))
    }.build()
}
