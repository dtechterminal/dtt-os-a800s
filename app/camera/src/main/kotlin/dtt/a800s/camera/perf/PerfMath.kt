package dtt.a800s.camera.perf

import dtt.a800s.i18n.tr
import dtt.a800s.i18n.trKey
import dtt.a800s.i18n.trOf
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.max
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.sqrt

/** The owner's units for Performance (Settings in the Performance section). */
enum class SpeedUnit(val wire: String, val mps: Double, val label: String) {
    KMH("kmh", Perf.KMH, "km/h"),
    MPH("mph", Perf.MPH, "mph");

    fun of(mps: Double): Double = mps / this.mps
    fun toMps(v: Double): Double = v * this.mps

    /** Metres for metric, feet for imperial. */
    val distanceLabel: String get() = if (this == KMH) "m" else "ft"
    fun distance(m: Double): Double = if (this == KMH) m else m / Perf.FOOT

    companion object {
        fun fromWire(w: String?): SpeedUnit? = entries.firstOrNull { it.wire == w }
    }
}

enum class PowerUnit(val label: String, val watts: Double) {
    KW("kW", 1000.0),
    HP("hp", 745.699872),
    PS("PS", 735.49875),
}

/**
 * The pure maths of the Performance screens: labels, splits from a result's trace, a drag-strip
 * timeslip, a power estimate from the vehicle's mass, a level-road estimate from the road grade,
 * and the §17.4 quality rules (for the simulated camera and the live GPS chip). Everything takes
 * SI units and returns SI units.
 */
object PerfMath {

    // ---- labels ----

    private val NAMED_DISTANCES = listOf(
        18.288 to "60 ft", 100.584 to "330 ft", Perf.MILE / 8 to trKey("1/8 mile"), 304.8 to "1000 ft",
        Perf.MILE / 4 to trKey("1/4 mile"), Perf.MILE / 2 to trKey("1/2 mile"), Perf.MILE to trKey("1 mile"),
    )

    /** As the camera names distances (core `distance_label`). */
    fun distanceLabel(m: Double): String =
        NAMED_DISTANCES.firstOrNull { abs(it.first - m) < 0.01 }?.second?.let(::trOf) ?: "0–${m.roundToInt()} m"

    /** "0–100 km/h", "100–0 km/h", "1/4 mile", in the unit the test was named in. */
    fun label(t: TestSetup): String {
        t.endDistanceM?.let { return distanceLabel(it) }
        val u = SpeedUnit.fromWire(t.unit) ?: SpeedUnit.KMH
        return "${u.of(t.startSpeedMps).roundToInt()}–${u.of(t.endSpeedMps).roundToInt()} ${u.label}"
    }

    // ---- custom test rules (TestSetup::validate in core, so the phone says why before the camera does) ----

    /** Null when the camera will accept [t]; otherwise what to tell the owner. */
    fun validate(t: TestSetup): String? {
        val max = 300 * Perf.KMH
        if (t.startSpeedMps !in 0.0..max || t.endSpeedMps !in 0.0..max) return tr("Speeds go from 0 to 300 km/h (186 mph).")
        t.endDistanceM?.let { d ->
            if (t.kind != Perf.ACCEL || t.startSpeedMps > 0) return tr("A distance test starts standing still.")
            if (d !in 10.0..3000.0) return tr("The distance must be between 10 m and 3,000 m.")
            return null
        }
        return when (t.kind) {
            Perf.ACCEL -> when {
                t.endSpeedMps < t.startSpeedMps + 5 * Perf.KMH - 1e-9 -> tr("The end speed must be at least 5 km/h (3 mph) above the start.")
                t.rollout && t.startSpeedMps > 0 -> tr("Rollout applies to standing starts only.")
                else -> null
            }
            Perf.DECEL -> when {
                t.startSpeedMps < t.endSpeedMps + 5 * Perf.KMH - 1e-9 -> tr("The start speed must be at least 5 km/h (3 mph) above the end.")
                t.startSpeedMps < 10 * Perf.KMH - 1e-9 -> tr("Braking tests start at 10 km/h (6 mph) or more.")
                t.rollout -> tr("Rollout applies to standing starts only.")
                (t.accelTriggerG ?: 0.3) !in 0.1..1.5 -> tr("The braking trigger must be between 0.1 g and 1.5 g.")
                else -> null
            }
            else -> tr("Unknown test.")
        }
    }

    // ---- splits from a trace ----

    /** A time into the run at which a speed or distance mark was reached, with the speed then. */
    data class Split(val label: String, val timeS: Double, val speedMps: Double, val distanceM: Double)

    /**
     * Speed marks crossed upward (acceleration) or downward (braking) after the start (t = 0),
     * interpolated between trace points, as the camera does (§17.3). Marks the run never reached
     * are left out. Times count from the start, so a 0–100 run shows 0–20, 0–40, … on the way.
     */
    fun speedSplits(trace: List<TracePoint>, marksMps: List<Double>, unit: SpeedUnit, decel: Boolean = false): List<Split> {
        val pts = trace.filter { it.tS >= 0 }
        if (pts.size < 2) return emptyList()
        val v0 = pts.first().speedMps
        return marksMps.mapNotNull { mark ->
            for (i in 1 until pts.size) {
                val a = pts[i - 1]
                val b = pts[i]
                val crosses = if (decel) a.speedMps >= mark && b.speedMps < mark else a.speedMps < mark && b.speedMps >= mark
                if (crosses && b.speedMps != a.speedMps) {
                    val f = (mark - a.speedMps) / (b.speedMps - a.speedMps)
                    val t = a.tS + f * (b.tS - a.tS)
                    val d = a.distanceM + f * (b.distanceM - a.distanceM)
                    // A standing start timed after the rollout foot still reads "0–60".
                    val from = if (!decel && v0 < STANDING_MPS) 0 else unit.of(v0).roundToInt()
                    return@mapNotNull Split("$from–${unit.of(mark).roundToInt()} ${unit.label}", t, mark, d)
                }
            }
            null
        }
    }

    /** Times at distance marks from the start, with the speed there (trap speed), interpolated. */
    fun distanceSplits(trace: List<TracePoint>, marksM: List<Double>): List<Split> {
        val pts = trace.filter { it.tS >= 0 }
        if (pts.size < 2) return emptyList()
        return marksM.mapNotNull { mark ->
            for (i in 1 until pts.size) {
                val a = pts[i - 1]
                val b = pts[i]
                if (a.distanceM < mark && b.distanceM >= mark && b.distanceM > a.distanceM) {
                    val f = (mark - a.distanceM) / (b.distanceM - a.distanceM)
                    return@mapNotNull Split(distanceLabel(mark), a.tS + f * (b.tS - a.tS), a.speedMps + f * (b.speedMps - a.speedMps), mark)
                }
            }
            null
        }
    }

    /** The drag-strip marks: 60 ft, 330 ft, 1/8 mile, 1000 ft, 1/4 mile. */
    /** Below this a run's first trace speed counts as a standing start (rollout: about 7 km/h). */
    const val STANDING_MPS = 3.0

    val TIMESLIP_M = listOf(18.288, 100.584, Perf.MILE / 8, 304.8, Perf.MILE / 4)

    /** The speed marks a run passes on the way, every 20 km/h or 10 mph up to its top speed. */
    fun speedMarks(trace: List<TracePoint>, unit: SpeedUnit, decel: Boolean): List<Double> {
        val pts = trace.filter { it.tS >= 0 }
        if (pts.isEmpty()) return emptyList()
        val step = if (unit == SpeedUnit.KMH) 20.0 else 10.0
        val start = unit.of(pts.first().speedMps)
        return if (!decel) {
            val top = unit.of(pts.maxOf { it.speedMps })
            generateSequence((kotlin.math.floor(start / step) + 1) * step) { it + step }.takeWhile { it <= top + 1e-9 }.map(unit::toMps).toList()
        } else {
            val low = unit.of(pts.minOf { it.speedMps })
            generateSequence((kotlin.math.ceil(start / step) - 1) * step) { it - step }.takeWhile { it >= max(low, 0.0) - 1e-9 && it > 0 }.map(unit::toMps).toList()
        }
    }

    // ---- power estimate ----

    /** What the power estimate needs from the vehicle (Garage). */
    data class Vehicle(
        /** With the driver and fuel, kg. */
        val massKg: Double,
        /** Drag area Cd·A, m² (0.6–0.8 for a car). */
        val cdA: Double = 0.7,
        /** Rolling resistance coefficient. */
        val crr: Double = 0.012,
        /** Drivetrain loss, 0–0.4, for the engine estimate. */
        val drivetrainLoss: Double = 0.15,
    )

    data class PowerPoint(val tS: Double, val speedMps: Double, val wheelW: Double)

    data class PowerEstimate(
        /** Peak power at the wheels, W. */
        val peakWheelW: Double,
        /** Peak wheel power divided by (1 − loss), W. */
        val peakEngineW: Double,
        val speedAtPeakMps: Double,
        val curve: List<PowerPoint>,
        /** The road grade used, %, when the trace had altitude. */
        val gradePct: Double?,
    )

    /**
     * Power from the speed trace: P = v·(m·a + ½·ρ·CdA·v² + Crr·m·g + m·g·sinθ), with `a` the
     * slope of a straight line fitted to the speed over a [windowS] window (GPS speed is too
     * noisy to difference point by point) and θ the run's mean grade from the altitudes. Only
     * the accelerating part counts. It is an estimate at the wheels; the engine figure adds the
     * drivetrain loss. Null without enough trace or mass.
     */
    fun power(trace: List<TracePoint>, v: Vehicle, rhoAir: Double = 1.225, windowS: Double = 0.6): PowerEstimate? {
        if (v.massKg <= 0) return null
        val pts = trace.filter { it.tS >= 0 }
        if (pts.size < 4) return null
        val grade = grade(pts)
        val sinT = (grade ?: 0.0) / 100.0 / sqrt(1 + ((grade ?: 0.0) / 100.0).pow(2))
        val curve = pts.indices.mapNotNull { i ->
            val p = pts[i]
            val win = pts.filter { abs(it.tS - p.tS) <= windowS / 2 + 1e-9 }
            if (win.size < 3) return@mapNotNull null
            val a = slope(win.map { it.tS }, win.map { it.speedMps }) ?: return@mapNotNull null
            if (a <= 0 || p.speedMps < 1.0) return@mapNotNull null
            val f = v.massKg * a + 0.5 * rhoAir * v.cdA * p.speedMps * p.speedMps + v.crr * v.massKg * Perf.G + v.massKg * Perf.G * sinT
            PowerPoint(p.tS, p.speedMps, max(0.0, f * p.speedMps))
        }
        val peak = curve.maxByOrNull { it.wheelW } ?: return null
        val loss = v.drivetrainLoss.coerceIn(0.0, 0.5)
        return PowerEstimate(peak.wheelW, peak.wheelW / (1 - loss), peak.speedMps, curve, grade)
    }

    /** Least-squares slope of y over x. */
    fun slope(x: List<Double>, y: List<Double>): Double? {
        val n = x.size
        if (n < 2) return null
        val mx = x.average()
        val my = y.average()
        var sxy = 0.0
        var sxx = 0.0
        for (i in 0 until n) {
            sxy += (x[i] - mx) * (y[i] - my)
            sxx += (x[i] - mx) * (x[i] - mx)
        }
        return if (sxx == 0.0) null else sxy / sxx
    }

    /** Mean grade of a stretch of trace from its altitudes (end minus start over distance), %. */
    fun grade(pts: List<TracePoint>): Double? {
        val withAlt = pts.filter { it.altM != null }
        if (withAlt.size < 2) return null
        val d = withAlt.last().distanceM - withAlt.first().distanceM
        if (d < 10) return null
        return (withAlt.last().altM!! - withAlt.first().altM!!) / d * 100
    }

    // ---- level road ----

    /**
     * What the time would have been on a level road, from the measured time and the grade
     * (positive uphill): an acceleration run gains g·sinθ of acceleration back, a braking run
     * loses it. Assumes a constant acceleration over the run, so it is an estimate, shown as one;
     * the camera's measured time is never changed. Null when it can't say.
     */
    fun levelTime(r: PerfResult): Double? {
        val t = r.timeS ?: return null
        val slope = r.slopePct ?: return null
        val test = r.test ?: return null
        if (t <= 0) return null
        val sinT = slope / 100 / sqrt(1 + (slope / 100).pow(2))
        val gs = Perf.G * sinT
        return when {
            test.endDistanceM != null -> {
                val d = r.distanceM ?: test.endDistanceM
                val a = 2 * d / (t * t)
                if (a + gs <= 0) null else sqrt(2 * d / (a + gs))
            }
            test.kind == Perf.ACCEL -> {
                val dv = test.endSpeedMps - (r.startSpeedMps ?: test.startSpeedMps)
                val a = dv / t
                if (a + gs <= 0) null else dv / (a + gs)
            }
            test.kind == Perf.DECEL -> {
                val dv = (r.startSpeedMps ?: test.startSpeedMps) - test.endSpeedMps
                val a = dv / t
                if (a - gs <= 0) null else dv / (a - gs)
            }
            else -> null
        }
    }

    /** Level-road stopping distance of a braking run (d·a / (a − g·sinθ)). */
    fun levelDistance(r: PerfResult): Double? {
        val test = r.test ?: return null
        if (test.kind != Perf.DECEL) return null
        val d = r.distanceM ?: return null
        val t = r.timeS ?: return null
        val slope = r.slopePct ?: return null
        val dv = (r.startSpeedMps ?: test.startSpeedMps) - test.endSpeedMps
        val a = dv / t
        val gs = Perf.G * slope / 100 / sqrt(1 + (slope / 100).pow(2))
        return if (a - gs <= 0) null else d * a / (a - gs)
    }

    /** A result counts as level when its grade is within [limitPct] either way (or unknown). */
    fun isLevel(r: PerfResult, limitPct: Double = 1.0): Boolean = r.slopePct?.let { abs(it) <= limitPct } ?: true

    /** Downhill beyond [limitPct] helps an acceleration run: such a run is flagged, not hidden. */
    fun downhillAssisted(r: PerfResult, limitPct: Double = 1.0): Boolean =
        r.kind == Perf.ACCEL && (r.slopePct ?: 0.0) < -limitPct

    // ---- quality (§17.4) ----

    data class Grade(val level: String, val notes: List<String>)

    /** The §17.4 table: the worst row wins. */
    fun quality(rateHz: Double, maxGapS: Double, invalidFix: Boolean, minSatellites: Int?, maxHdop: Double?): Grade {
        val notes = mutableListOf<String>()
        var level = 0 // 0 good, 1 fair, 2 poor
        fun row(note: String, l: Int) {
            if (l > 0) notes += note
            level = max(level, l)
        }
        row("low_rate", if (rateHz >= 8 - 1e-9) 0 else if (rateHz >= 1.8 - 1e-9) 1 else 2)
        row("gap", if (maxGapS <= 0.25 + 1e-9) 0 else if (maxGapS <= 0.6 + 1e-9) 1 else 2)
        row("invalid_fix", if (invalidFix) 2 else 0)
        minSatellites?.let { row("few_satellites", if (it >= 6) 0 else if (it == 5) 1 else 2) }
        maxHdop?.let { row("high_hdop", if (it <= 2.0 + 1e-9) 0 else if (it <= 4.0 + 1e-9) 1 else 2) }
        return Grade(listOf(Perf.GOOD, Perf.FAIR, Perf.POOR)[level], notes)
    }

    /** The owner-facing words for a quality note. */
    fun noteText(note: String): String = when (note) {
        "low_rate" -> tr("GPS updates were slow")
        "gap" -> tr("GPS dropped out for a moment")
        "invalid_fix" -> tr("GPS lost its fix")
        "few_satellites" -> tr("Few satellites")
        "high_hdop" -> tr("Weak satellite geometry")
        else -> note.replace('_', ' ')
    }

    // ---- states (§17.4 colours, the camera's words) ----

    /** The test-state colour: by state, not quality; red when there is no fix or the GPS is poor. */
    enum class Tone { WAITING, ARMED, RUNNING, DONE, POOR, IDLE }

    fun tone(s: PerfState): Tone {
        val gps = s.gps
        val noFix = gps != null && (gps.fix == "none" || gps.quality == Perf.POOR || gps.quality == "none")
        return when {
            s.state == Perf.UNAVAILABLE || s.state == Perf.INACTIVE -> Tone.IDLE
            noFix && s.state in setOf(Perf.WAITING, Perf.ARMED, Perf.RUNNING) -> Tone.POOR
            s.state == Perf.WAITING -> Tone.WAITING
            s.state == Perf.ARMED -> Tone.ARMED
            s.state == Perf.RUNNING -> Tone.RUNNING
            s.state == Perf.DONE -> Tone.DONE
            else -> Tone.IDLE
        }
    }

    /** The status headline, as the camera's own Performance screen says it (shell/src/perf.rs). */
    fun stateWord(s: PerfState): String = when (s.state) {
        Perf.WAITING -> when (s.waitingFor) {
            "stop" -> tr("STOP")
            "slow_down" -> tr("SLOW DOWN")
            "speed_up" -> tr("SPEED UP")
            "accel_axis" -> tr("CALIBRATE")
            else -> tr("NO GPS")
        }
        Perf.ARMED -> tr("READY")
        Perf.RUNNING -> tr("TIMING")
        Perf.DONE -> tr("DONE")
        Perf.IDLE -> tr("NOT ARMED")
        Perf.INACTIVE -> tr("NOT ARMED")
        else -> tr("NOT AVAILABLE")
    }

    /** The line under the headline, in the camera's words; speeds in [unit]. */
    fun stateHint(s: PerfState, unit: SpeedUnit): String {
        val t = s.test
        fun u(mps: Double) = "${unit.of(mps).roundToInt()} ${unit.label}"
        return when (s.state) {
            Perf.WAITING -> when (s.waitingFor) {
                "stop" -> tr("Come to a stop to arm")
                "slow_down" -> tr("Get below {0}", u(t?.startSpeedMps ?: 0.0))
                "speed_up" -> tr("Get near {0}", u(t?.startSpeedMps ?: 0.0))
                "accel_axis" -> tr("Stand still, then drive straight")
                else -> tr("Waiting for a fix")
            }
            Perf.ARMED -> when {
                t?.kind == Perf.DECEL -> tr("Brake from {0}", u(t.startSpeedMps))
                t == null || t.isStanding -> tr("Launch when ready")
                else -> tr("Timing starts at {0}", u(t.startSpeedMps))
            }
            Perf.RUNNING -> tr("Timing")
            Perf.DONE -> tr("Ready for the next run")
            Perf.IDLE, Perf.INACTIVE -> tr("Press Arm to start")
            else -> tr("The Performance service is not running")
        }
    }

    /** The camera's words for Performance errors (shell/src/perf.rs). */
    fun errorText(code: String): String = when (code) {
        "no_fix" -> tr("No GPS fix yet")
        "no_heading" -> tr("Drive a little first")
        "no_line" -> tr("Set the start line first")
        "no_session" -> tr("No lap session")
        "busy" -> tr("Stop the lap session first")
        "heat" -> tr("Too hot for tests")
        "invalid_value" -> tr("The camera refused this test")
        "not_supported" -> tr("This camera has no Performance mode")
        "not_connected" -> tr("Not connected to the camera")
        else -> tr("Performance not available ({0})", code)
    }

    // ---- air (weather correction, SAE J1349 style) ----

    /** Air density, kg/m³, from temperature (°C), station pressure (hPa) and relative humidity (%). */
    fun airDensity(tempC: Double, pressureHpa: Double, humidityPct: Double): Double {
        val tk = tempC + 273.15
        // Tetens: saturation vapour pressure in hPa.
        val es = 6.1078 * 10.0.pow(7.5 * tempC / (237.3 + tempC))
        val pv = humidityPct.coerceIn(0.0, 100.0) / 100 * es
        val pd = pressureHpa - pv
        return (pd * 100) / (287.058 * tk) + (pv * 100) / (461.495 * tk)
    }

    /** ISA density altitude, m, for an air density. */
    fun densityAltitude(rho: Double): Double = 44330.8 * (1 - (rho / 1.225).pow(0.234969))

    /**
     * SAE J1349 power correction factor to 25 °C, 990 hPa dry air: multiply the measured power by
     * it. `1.18·(990/pd)·sqrt((T+273)/298) − 0.18`.
     */
    fun saeCorrection(tempC: Double, pressureHpa: Double, humidityPct: Double): Double {
        val es = 6.1078 * 10.0.pow(7.5 * tempC / (237.3 + tempC))
        val pd = pressureHpa - humidityPct.coerceIn(0.0, 100.0) / 100 * es
        return 1.18 * (990.0 / pd) * sqrt((tempC + 273.15) / 298.15) - 0.18
    }

    /** Barometric altitude, m, from station pressure and sea-level pressure (hPa). */
    fun pressureAltitude(pressureHpa: Double, seaLevelHpa: Double = 1013.25): Double =
        44330.8 * (1 - (pressureHpa / seaLevelHpa).pow(1 / 5.255))

    // Kept for tests: e and ln are used to check the closed forms of the simulated drive.
    internal fun expDecaySpeed(vmax: Double, a0: Double, t: Double) = vmax * (1 - exp(-a0 * t / vmax))
    internal fun expDecayTime(vmax: Double, a0: Double, v: Double) = -vmax / a0 * ln(1 - v / vmax)
}
