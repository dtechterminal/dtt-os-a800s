package dtt.a800s.ui.common

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

/**
 * The stroke icons of the Draft 3 canvas (24-unit grid, 2-unit round strokes), so the app needs no
 * icon library. Paths are copied from the canvas boards where they exist there.
 */
object DttIcons {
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
        "M${x + r},${y}h${w - 2 * r}a$r,$r 0 0 1 $r,${r}v${h - 2 * r}a$r,$r 0 0 1 ${-r},${r}h${-(w - 2 * r)}a$r,$r 0 0 1 ${-r},${-r}v${-(h - 2 * r)}a$r,$r 0 0 1 $r,${-r}z"

    /**
     * A cog: eight flat-topped teeth on a ring with a hole, so it reads as "settings" and not as
     * the sun / brightness glyph the earlier rays-around-a-circle drawing looked like.
     */
    private fun gear(teeth: Int = 8, outer: Float = 9.6f, root: Float = 7.2f): String {
        val sb = StringBuilder()
        val step = 360.0 / teeth
        fun pt(deg: Double, r: Float): String {
            val a = Math.toRadians(deg - 90)
            return "%.2f,%.2f".format(java.util.Locale.ROOT, 12 + r * kotlin.math.cos(a), 12 + r * kotlin.math.sin(a))
        }
        for (k in 0 until teeth) {
            val c = k * step
            val baseHalf = step * 0.34
            val tipHalf = step * 0.2
            sb.append(if (k == 0) "M" else "L").append(pt(c - baseHalf, root))
            sb.append("L").append(pt(c - tipHalf, outer)).append("L").append(pt(c + tipHalf, outer)).append("L").append(pt(c + baseHalf, root))
            sb.append("A$root,$root 0 0 1 ").append(pt(c + step - baseHalf, root))
        }
        return sb.append("Z").toString()
    }

    val Back = icon("back", "M19 12H5M11 6l-6 6 6 6", mirror = true)
    val Settings = icon("settings", gear(), circle(12f, 12f, 3f))
    val Plus = icon("plus", "M12 5v14M5 12h14")
    val Minus = icon("minus", "M5 12h14")
    val FullScreen = icon("full_screen", "M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5")
    val ExitFullScreen = icon("exit_full_screen", "M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5")
    val Photo = icon("photo", "M4 8h3l2-3h6l2 3h3v11H4z", circle(12f, 13f, 3.5f))
    val Lock = icon("lock", rrect(5f, 11f, 14f, 9f, 2f), "M8 11V8a4 4 0 0 1 8 0v3")
    val Unlock = icon("unlock", rrect(5f, 11f, 14f, 9f, 2f), "M8 11V8a4 4 0 0 1 7.5-2")
    val Speaker = icon("speaker", "M4 9.5h3.5L12 6v12l-4.5-3.5H4z", "M15.5 9.5a3.5 3.5 0 0 1 0 5M18 7a7 7 0 0 1 0 10")
    val Mic = icon("mic", rrect(9f, 3f, 6f, 11f, 3f), "M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21")
    val MicOff = icon("mic_off", rrect(9f, 3f, 6f, 11f, 3f), "M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M4 4l16 16")
    val Close = icon("close", "M6 6l12 12M18 6L6 18")
    val ChevronDown = icon("chevron_down", "M6 9l6 6 6-6")
    val ChevronUp = icon("chevron_up", "M6 15l6-6 6 6")
    val ChevronRight = icon("chevron_right", "M9 6l6 6-6 6", mirror = true)
    val Swap = icon("swap", "M4 8h14M15 5l3 3-3 3M20 16H6M9 13l-3 3 3 3")
    val Download = icon("download", "M12 4v11M7.5 10.5L12 15l4.5-4.5M5 20h14")
    val Share = icon("share", circle(6f, 12f, 2.3f), circle(17f, 6f, 2.3f), circle(17f, 18f, 2.3f), "M8 11l7-4M8 13l7 4")
    val Delete = icon("delete", "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5")
    val Search = icon("search", circle(11f, 11f, 6f), "M20 20l-4.5-4.5")
    val Check = icon("check", "M5 12.5l4.5 4.5L19 7.5")
    val More = icon("more", "M12 5h.01M12 12h.01M12 19h.01", width = 3f)
    val Calendar = icon("calendar", rrect(4f, 5f, 16f, 15f, 2.5f), "M4 10h16M8 3v4M16 3v4")
    val Bolt = icon("bolt", "M13 2L5 13h6l-1 9 8-11h-6z")
    val Heat = icon("heat", "M10 4a2 2 0 0 1 4 0v9.5a4 4 0 1 1-4 0z", "M12 10v6")
    val Storage = icon("storage", "M7 3h8l4 4v14H7z", "M10 7v3M13 7v3M16 9v1")
    val Gps = icon("gps", circle(12f, 10f, 3f), "M12 21s-6.5-6-6.5-11a6.5 6.5 0 0 1 13 0c0 5-6.5 11-6.5 11z")
    val Parking = icon("parking", rrect(4f, 4f, 16f, 16f, 4f), "M10 17V7h3a3 3 0 0 1 0 6h-3")
    val Route = icon("route", circle(6f, 18f, 2.3f), circle(18f, 6f, 2.3f), "M8 18h7a3 3 0 0 0 0-6H9a3 3 0 0 1 0-6h7")
    val Library = icon("library", rrect(3f, 4f, 8f, 7f, 1.5f), rrect(13f, 4f, 8f, 7f, 1.5f), rrect(3f, 13f, 8f, 7f, 1.5f), rrect(13f, 13f, 8f, 7f, 1.5f))
    val Wifi = icon("wifi", "M2.5 9a14 14 0 0 1 19 0M5.5 12.5a9.5 9.5 0 0 1 13 0M8.7 16a5 5 0 0 1 6.6 0M12 19.5h.01")
    val Car = icon("car", "M4 16v-4l2-5h12l2 5v4zM4 16v2.5M20 16v2.5", circle(8f, 13.5f, 0.6f), circle(16f, 13.5f, 0.6f))
    val Update = icon("update", circle(12f, 12f, 8.5f), "M12 16.5v-9M8.5 11L12 7.5l3.5 3.5")
    val Play = icon("play", "M8 5v14l11-7z")
    val Info = icon("info", circle(12f, 12f, 8.5f), "M12 11v5.5M12 7.8h.01")
    val Bluetooth = icon("bluetooth", "M7 7l10 10-5 4V3l5 4L7 17")
    val Tile = icon("tile", rrect(3f, 7f, 18f, 10f, 5f), circle(8f, 12f, 2f))
    val Widget = icon("widget", rrect(3f, 3f, 18f, 18f, 4f), "M3 12h18")
    val Bell = icon("bell", "M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15zM10 20.5a2 2 0 0 0 4 0")
    val Shield = icon("shield", "M12 3l7.5 3v5.5c0 4.5-3.2 8-7.5 9.5-4.3-1.5-7.5-5-7.5-9.5V6z", "M8.5 12l2.5 2.5 4.5-5")
    val Moon = icon("moon", "M19 14.5A7.5 7.5 0 0 1 9.5 5a7.5 7.5 0 1 0 9.5 9.5z")
    val Camera = icon("camera", rrect(3f, 6f, 18f, 13f, 3f), circle(12f, 12.5f, 3.5f), "M8 6l1.5-2.5h5L16 6")
    val Link = icon("link", "M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1")
    val NotEvent = icon("not_event", "M13 2L5 13h6l-1 9 8-11h-6z", "M4 4l16 16")
}
