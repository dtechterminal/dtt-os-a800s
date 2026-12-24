package dtt.a800s.ui.common

import dtt.a800s.i18n.tr
import java.time.Duration
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale
import kotlin.math.roundToInt

/** Display formatting (device locale). Wire formats use the root locale in :camera instead. */
object Format {
    fun degrees(c: Double): String = "${c.roundToInt()}°"

    fun percent(p: Int): String = "$p%"

    fun bytes(b: Long): String = when {
        b >= 1_000_000_000L -> String.format(Locale.getDefault(), "%.0f GB", b / 1e9)
        b >= 1_000_000L -> String.format(Locale.getDefault(), "%.1f MB", b / 1e6)
        b >= 1_000L -> String.format(Locale.getDefault(), "%.0f kB", b / 1e3)
        else -> "$b B"
    }

    fun clipDuration(s: Double?): String {
        if (s == null) return ""
        val t = s.roundToInt()
        return "%d:%02d".format(Locale.getDefault(), t / 60, t % 60)
    }

    fun km(m: Double): String = String.format(Locale.getDefault(), "%.1f km", m / 1000)

    fun minutes(s: Long): String = if (s >= 3600) "${s / 3600} h ${(s % 3600) / 60} min" else "${(s + 30) / 60} min"

    fun hoursMinutes(d: Duration): String = "${d.toHours()} h ${d.toMinutes() % 60} m"

    fun time(t: LocalDateTime): String = t.toLocalTime().format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT))

    fun time(t: Instant, zone: ZoneId = ZoneId.systemDefault()): String = time(LocalDateTime.ofInstant(t, zone))

    fun day(d: LocalDate, today: LocalDate = LocalDate.now()): String = when (d) {
        today -> tr("Today")
        today.minusDays(1) -> tr("Yesterday")
        else -> d.format(DateTimeFormatter.ofPattern("EEE d MMM", Locale.getDefault()))
    }

    fun dayTime(t: LocalDateTime, today: LocalDate = LocalDate.now()): String = "${day(t.toLocalDate(), today)} ${time(t)}"

    /** "Office → Home". The arrow points to the second name, which is on the left when the names are Persian. */
    fun way(from: String, to: String): String = if (hasRightToLeft(from) || hasRightToLeft(to)) "$from ← $to" else "$from → $to"

    fun g(g: Double): String = String.format(Locale.getDefault(), "%.1f g", g)

    /** "3840x2160" → "4K", "1920x1080" → "1080p" (the boards' "REC 4K + 1080p"); null when unparseable. */
    fun resolution(wxh: String?): String? {
        val h = wxh?.substringAfter('x', "")?.toIntOrNull() ?: return null
        return if (h >= 2160) "4K" else "${h}p"
    }

    /** Whole kilometres, as the boards write distances ("212 km"). */
    /** A distance around a point: "250 m", "1 km". */
    fun radius(m: Int): String = if (m >= 1000 && m % 1000 == 0) "${m / 1000} km" else "$m m"

    fun kmWhole(m: Double): String = "${(m / 1000).roundToInt()} km"

    fun speedKmh(mps: Double?): String = mps?.let { "${(it * 3.6).roundToInt()} km/h" } ?: "–"
}
