package dtt.a800s.camera.perf

import java.time.Instant

/*
 * Performance mode (docs/API.md §17) as the app sees it. SI units throughout, as on the wire
 * (§2.1): speeds in m/s, distances in metres, times in seconds, accelerations in g. Enum-like
 * values stay strings so a new value from a newer camera never breaks the app; the constants in
 * [Perf] name the ones the screens react to.
 */

object Perf {
    const val KMH = 1.0 / 3.6
    const val MPH = 0.44704
    const val FOOT = 0.3048
    const val MILE = 1609.344
    const val G = 9.80665

    /** `test.kind`. */
    const val ACCEL = "accel"
    const val DECEL = "decel"
    const val LAP = "lap"

    /** `performance.state`. */
    const val UNAVAILABLE = "unavailable"
    const val INACTIVE = "inactive"
    const val IDLE = "idle"
    const val WAITING = "waiting"
    const val ARMED = "armed"
    const val RUNNING = "running"
    const val DONE = "done"

    /** Result and GPS quality (§17.4). */
    const val GOOD = "good"
    const val FAIR = "fair"
    const val POOR = "poor"
}

/** A test setup (§17.3). [endDistanceM] makes a distance test (standing starts only). */
data class TestSetup(
    val kind: String,
    val preset: String? = null,
    val startSpeedMps: Double = 0.0,
    val endSpeedMps: Double = 0.0,
    val rollout: Boolean = false,
    /** Deceleration: `speed` (default) or `accel`. */
    val trigger: String? = null,
    val accelTriggerG: Double? = null,
    /** `kmh` or `mph`: the unit the test was named in. */
    val unit: String? = null,
    val endDistanceM: Double? = null,
) {
    val isDistance: Boolean get() = endDistanceM != null
    val isStanding: Boolean get() = kind == Perf.ACCEL && startSpeedMps <= 0.0
}

/** `GET /api/v1/performance/presets`. */
data class PerfPreset(val id: String, val label: String, val test: TestSetup)

/** `performance.gps`. */
data class PerfGps(
    val rateHz: Double? = null,
    /** `none`, `2d`, `3d`. */
    val fix: String? = null,
    val satellites: Int? = null,
    /** `good`, `fair`, `poor`, `none`. */
    val quality: String? = null,
    /** Constellation setting (§17.7). */
    val mode: String? = null,
    /** Satellites used per system: `gps`, `glonass`, `galileo`, `bds`. */
    val used: Map<String, Int> = emptyMap(),
)

/** `performance.accel`. */
data class PerfAccel(
    /** `absent`, `calibrating`, `ready`. */
    val state: String? = null,
    val rangeG: Double? = null,
    val rateHz: Double? = null,
    val axisLearned: Boolean = false,
)

/** A start/finish line (§17.5). */
data class LapLine(val lat: Double, val lon: Double, val headingDeg: Double, val widthM: Double = 30.0)

/** `performance.lap`. */
data class PerfLapState(
    /** `off`, `waiting`, `timing`. */
    val state: String = "off",
    val line: LapLine? = null,
    val laps: Int = 0,
    val lastLapS: Double? = null,
    val bestLapS: Double? = null,
    val referenceLapS: Double? = null,
    /** `session_best` or `result`. */
    val reference: String? = null,
)

/** The `performance` section (§17.1). */
data class PerfState(
    val state: String = Perf.UNAVAILABLE,
    /** While `waiting`: `stop`, `slow_down`, `speed_up`, `gps`, `accel_axis`. */
    val waitingFor: String? = null,
    val test: TestSetup? = null,
    val gps: PerfGps? = null,
    val accel: PerfAccel? = null,
    val lap: PerfLapState? = null,
    val lastResultId: String? = null,
)

data class RunLive(val elapsedS: Double, val distanceM: Double)

data class LapLive(val lap: Int, val elapsedS: Double, val distanceM: Double, val deltaS: Double?)

/** A live sample (§17.2): one per GPS fix while performance mode is active. Display only. */
data class LiveSample(
    val time: Instant?,
    val valid: Boolean,
    val speedMps: Double,
    val headingDeg: Double? = null,
    val lat: Double? = null,
    val lon: Double? = null,
    val satellites: Int? = null,
    val rateHz: Double = 0.0,
    val gLong: Double? = null,
    val gLat: Double? = null,
    /** `accel` or `gps`. */
    val gSource: String? = null,
    val maxSpeedMps: Double = 0.0,
    val avgSpeedMps: Double = 0.0,
    val tripDistanceM: Double = 0.0,
    val tripTimeS: Double = 0.0,
    val run: RunLive? = null,
    val lap: LapLive? = null,
)

/** The part of a clip a result covers (§17.6). */
data class ClipRange(val clipId: String, val clipFromS: Double, val clipToS: Double, val resultFromS: Double)

/** `ResultSummary` (§17.6). */
data class PerfResult(
    val id: String,
    /** `accel`, `decel` or `lap`. */
    val kind: String,
    val test: TestSetup? = null,
    val startedAt: Instant? = null,
    /** Camera wall time of the start, as the camera wrote it (no zone). */
    val localTime: String? = null,
    val timeS: Double? = null,
    val distanceM: Double? = null,
    val startSpeedMps: Double? = null,
    val mfddMps2: Double? = null,
    val correctedDistanceM: Double? = null,
    val peakG: Double? = null,
    val trapSpeedMps: Double? = null,
    val elevationChangeM: Double? = null,
    val slopePct: Double? = null,
    val quality: String = Perf.GOOD,
    val qualityNotes: List<String> = emptyList(),
    /** `gps` or `fused`. */
    val timing: String? = null,
    val rateHz: Double = 0.0,
    val maxGapS: Double = 0.0,
    val minSatellites: Int? = null,
    val maxHdop: Double? = null,
    val laps: Int? = null,
    val clips: List<ClipRange> = emptyList(),
)

data class TracePoint(
    /** Seconds since the start (negative in the 2 s lead-in). */
    val tS: Double,
    val speedMps: Double,
    val distanceM: Double,
    val lat: Double? = null,
    val lon: Double? = null,
    val headingDeg: Double? = null,
    val gLong: Double? = null,
    val altM: Double? = null,
)

data class PerfLap(
    val n: Int,
    val timeS: Double,
    val distanceM: Double,
    val maxSpeedMps: Double,
    val minSpeedMps: Double,
    val quality: String,
    val startedAt: Instant?,
)

/** `GET /api/v1/performance/results/{id}`. */
data class PerfResultDetail(
    val result: PerfResult,
    val laps: List<PerfLap> = emptyList(),
    val line: LapLine? = null,
    val trace: List<TracePoint> = emptyList(),
)

data class PerfResultsPage(val items: List<PerfResult>, val nextCursor: String?)

/** Export formats (§17.6). */
enum class PerfExport(val wire: String, val extension: String, val mime: String) {
    CSV("csv", "csv", "text/csv"),
    VBO("vbo", "vbo", "text/plain"),
}
