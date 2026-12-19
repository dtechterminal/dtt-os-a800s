package dtt.a800s.camera.logic

import kotlin.math.abs
import kotlin.math.floor

/**
 * GPS log lines with the v1 rules (API §8.6): `ts,status,lat,lon,heading,speed,a1,a2,a3,clip,0,0,0`,
 * `ts` UTC Unix seconds, column 5 the heading in 0.01° and column 6 the speed in cm/s (Q8).
 * [Line.Point] carries degrees and km/h, converted here as in dtt-core.
 *
 * The simulated camera's parser (the real camera's logs go through dtt-core); tested against
 * contracts/vectors/gps_lines.json.
 */
object GpsLines {
    private val TS = Regex("^[0-9]{1,12}$")
    private val DECIMAL = Regex("^-?[0-9]+(\\.[0-9]+)?$")

    sealed interface Line {
        data object Empty : Line
        data class Header(val version: String) : Line
        data class NoFix(val status: String) : Line
        data class Invalid(val error: String) : Line
        data class Point(
            val t: Long,
            val lat: Double,
            val lon: Double,
            /** km/h. */
            val speed: Double?,
            /** Degrees from north. */
            val heading: Double?,
            val aux: List<Double?>,
            val clip: String?,
        ) : Line
    }

    fun parse(raw: String): Line {
        val line = raw.trim()
        if (line.isEmpty()) return Line.Empty
        if (line.startsWith("$")) return Line.Header(line.substring(1))
        val f = line.split(',').map { it.trim() }
        if (f.size < 6) return Line.Invalid("fields")
        if (f[1] != "A") return Line.NoFix(f[1])
        if (!TS.matches(f[0])) return Line.Invalid("ts")
        if (!DECIMAL.matches(f[2]) || !DECIMAL.matches(f[3])) return Line.Invalid("latlon")
        var lat = f[2].toDouble()
        var lon = f[3].toDouble()
        if (lat == 0.0 && lon == 0.0) return Line.Invalid("zero")
        if (abs(lat) > 90) lat = fromDdmm(lat)
        if (abs(lon) > 180) lon = fromDdmm(lon)
        if (abs(lat) > 90 || abs(lon) > 180) return Line.Invalid("range")
        val aux = (6..8).map { i -> f.getOrNull(i)?.let(::number) }
        val clip = f.getOrNull(9)?.takeIf { ClipNames.parse(it) is ClipNames.Result.Valid }
        val heading = number(f[4])?.let { it / 100 }
        val speed = number(f[5])?.let { it * 36 / 1000 } // cm/s → km/h, exact for whole cm/s
        return Line.Point(f[0].toLong(), lat, lon, speed, heading, aux, clip)
    }

    /** NMEA `ddmm.mmmm` → degrees (the camweb heuristic, API §8.6). */
    private fun fromDdmm(v: Double): Double {
        val a = abs(v)
        val deg = floor(a / 100)
        val r = deg + (a - deg * 100) / 60
        return if (v < 0) -r else r
    }

    private fun number(s: String): Double? = if (DECIMAL.matches(s)) s.toDouble() else null

    fun points(text: String): List<Line.Point> = text.lineSequence().map(::parse).filterIsInstance<Line.Point>().toList()
}
