package dtt.a800s.camera.fake

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.perf.ClipRange
import dtt.a800s.camera.perf.LapLine
import dtt.a800s.camera.perf.LapLive
import dtt.a800s.camera.perf.LiveSample
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfAccel
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfGps
import dtt.a800s.camera.perf.PerfLap
import dtt.a800s.camera.perf.PerfLapState
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PerfPreset
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.PerfResultsPage
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.RunLive
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.camera.perf.TracePoint
import java.time.Instant
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/**
 * The simulated camera's Performance service (API §17): a scripted drive on an empty field and
 * an engine that follows the §17.3 rules (arming, standing and rolling starts, rollout, distance
 * tests, braking with MFDD, aborts), lap timing against a line (§17.5) and saved results with
 * traces (§17.6). It is a stand-in for perfd so every screen works in the emulator and view models
 * can be tested; it is not perfd (no NMEA, no fusion, no quality degradation except where noted).
 *
 * The drive repeats: stand 6 s; launch to 230 km/h with a falling acceleration (6 m/s² at rest,
 * 0–100 km/h in about 5.7 s, the quarter mile in about 14 s); cruise 2 s; brake to 0 at 9.5 m/s²;
 * stand 6 s; up to 72 km/h and four laps of a circle of 80 m radius; brake; stand 8 s. The straight
 * falls 0.5 % (results carry a slope), the circle is level.
 *
 * Performance mode is active while a stream listens ([listen]), a test is armed, or a lap session
 * runs; only then does the drive advance and samples flow, at 10 per second of [scope] time.
 */
class FakePerformance(
    private val scope: CoroutineScope,
    private val clock: () -> Instant,
    private val zone: ZoneId,
    /** Clips a result overlaps, by its start (the fake camera's own clips). */
    private val clipsAt: (Instant, Double) -> List<ClipRange> = { _, _ -> emptyList() },
    seedHistory: Boolean = true,
) {
    private val lock = Any()
    private val sim = Sim()
    private val results = linkedMapOf<String, Stored>()
    private var listeners = 0
    private var loop: Job? = null
    private var gpsMode = "chip"
    private var doneUntil = 0.0

    private val _state = MutableStateFlow(PerfState(Perf.INACTIVE))
    val state: StateFlow<PerfState> = _state.asStateFlow()

    private val _samples = MutableSharedFlow<LiveSample>(extraBufferCapacity = 64)
    val samples: SharedFlow<LiveSample> = _samples.asSharedFlow()

    private val _saved = MutableSharedFlow<PerfResult>(extraBufferCapacity = 16)
    /** Each saved test, and a lap session after each lap (the `performance_result` event). */
    val saved: SharedFlow<PerfResult> = _saved.asSharedFlow()

    init {
        if (seedHistory) seed()
        publish()
    }

    // ---- activity ----

    /** A stream opened with `performance = true` starts or stops listening. */
    fun listen(on: Boolean) {
        synchronized(lock) { listeners = max(0, listeners + if (on) 1 else -1) }
        refresh()
    }

    private fun active(): Boolean = listeners > 0 || sim.setup != null && sim.armed || sim.lap.session

    private fun refresh() {
        synchronized(lock) {
            if (active() && loop?.isActive != true) {
                loop = scope.launch {
                    while (true) {
                        delay(TICK_MS)
                        val saved = synchronized(lock) {
                            if (!active()) {
                                loop = null
                                null
                            } else {
                                sim.advance(TICK_MS / 1000.0, clock())
                            }
                        } ?: break
                        for (s in saved) store(s)
                        emitSample()
                        publish()
                    }
                }
            }
        }
        publish()
    }

    private fun emitSample() {
        val s = synchronized(lock) { sim.sample(clock()) }
        _samples.tryEmit(s)
    }

    private fun publish() {
        _state.value = synchronized(lock) { section() }
    }

    private fun section(): PerfState {
        val on = active()
        val st = when {
            !on -> Perf.INACTIVE
            sim.armed && sim.setup != null -> when {
                sim.phase == Phase.RUNNING -> Perf.RUNNING
                sim.t < doneUntil -> Perf.DONE
                sim.phase == Phase.ARMED -> Perf.ARMED
                else -> Perf.WAITING
            }
            else -> Perf.IDLE
        }
        val lap = sim.lap
        return PerfState(
            state = st,
            waitingFor = sim.waitingFor.takeIf { st == Perf.WAITING },
            test = sim.setup,
            gps = PerfGps(if (on) 10.0 else 2.0, "3d", 14, Perf.GOOD, gpsMode, mapOf("gps" to 8, "glonass" to 0, "galileo" to 0, "bds" to 6)),
            accel = PerfAccel("ready", 2.0, 32.0, true),
            lap = PerfLapState(
                state = when { !lap.session -> "off"; lap.crossings.isEmpty() -> "waiting"; else -> "timing" },
                line = lap.line,
                laps = lap.laps.size,
                lastLapS = lap.laps.lastOrNull()?.timeS,
                bestLapS = lap.laps.minOfOrNull { it.timeS },
                referenceLapS = lap.reference?.timeS ?: lap.laps.minOfOrNull { it.timeS },
                reference = if (lap.reference != null) "result" else "session_best",
            ),
            lastResultId = results.keys.lastOrNull(),
        )
    }

    private fun store(s: Stored) {
        synchronized(lock) {
            results.remove(s.result.id)
            results[s.result.id] = s
            if (s.result.kind != Perf.LAP) doneUntil = sim.t + 1.5
        }
        _saved.tryEmit(s.result)
    }

    // ---- API ----

    fun presets(): List<PerfPreset> = PRESETS.map { PerfPreset(it.preset!!, PerfMath.label(it), it) }

    fun setTest(setup: TestSetup): TestSetup {
        val t = resolve(setup)
        synchronized(lock) {
            if (sim.lap.session) throw CameraApiException(ErrorCodes.BUSY, "Stop the lap session first.", 409)
            sim.setup = t
            sim.rearm()
        }
        publish()
        return t
    }

    fun arm(setup: TestSetup?) {
        synchronized(lock) {
            if (sim.lap.session) throw CameraApiException(ErrorCodes.BUSY, "Stop the lap session first.", 409)
            if (setup != null) sim.setup = resolve(setup)
            if (sim.setup == null) sim.setup = PRESETS.first()
            sim.armed = true
            sim.rearm()
        }
        refresh()
    }

    fun cancel() {
        synchronized(lock) {
            sim.armed = false
            sim.phase = Phase.WAITING
        }
        refresh()
    }

    fun speedReset() {
        synchronized(lock) { sim.resetStats() }
    }

    fun setGpsMode(mode: String) {
        if (mode !in GPS_MODES) throw CameraApiException(ErrorCodes.INVALID_VALUE, "unknown mode $mode", 400)
        synchronized(lock) { gpsMode = mode }
        publish()
    }

    fun lineSet(line: LapLine?, widthM: Double?): LapLine {
        val l = synchronized(lock) {
            val l = line ?: run {
                if (sim.drive.v < 1.0) throw CameraApiException(ErrorCodes.NO_HEADING, "Drive a little first.", 409)
                LapLine(sim.drive.lat, sim.drive.lon, sim.drive.heading, widthM ?: 30.0)
            }
            if (l.widthM !in 4.0..200.0) throw CameraApiException(ErrorCodes.INVALID_VALUE, "width_m must be between 4 and 200", 400)
            sim.lap.line = l
            l
        }
        publish()
        return l
    }

    fun lineClear() {
        synchronized(lock) {
            if (sim.lap.session) throw CameraApiException(ErrorCodes.BUSY, "Stop the lap session first.", 409)
            sim.lap.line = null
        }
        publish()
    }

    fun lapStart() {
        synchronized(lock) {
            if (sim.lap.line == null) throw CameraApiException(ErrorCodes.NO_LINE, "Set the start line first.", 409)
            if (sim.armed) throw CameraApiException(ErrorCodes.BUSY, "Cancel the test first.", 409)
            sim.lap.start()
        }
        refresh()
    }

    fun lapStop(): String? {
        val id = synchronized(lock) {
            val id = sim.lap.resultId
            sim.lap.session = false
            id
        }
        refresh()
        return id
    }

    fun referenceSet(resultId: String, lap: Int?) {
        synchronized(lock) {
            val r = results[resultId] ?: throw CameraApiException(ErrorCodes.NOT_FOUND, "No such result.", 404)
            val laps = r.laps
            val n = lap ?: laps.minByOrNull { it.timeS }?.n ?: throw CameraApiException(ErrorCodes.INVALID_VALUE, "That result has no laps.", 400)
            val table = r.lapTables[n] ?: throw CameraApiException(ErrorCodes.INVALID_VALUE, "No lap $n.", 400)
            sim.lap.reference = Reference(laps.first { it.n == n }.timeS, table)
        }
        publish()
    }

    fun referenceClear() {
        synchronized(lock) { sim.lap.reference = null }
        publish()
    }

    fun list(limit: Int, cursor: String?): PerfResultsPage = synchronized(lock) {
        val all = results.values.map { it.result }.sortedByDescending { it.startedAt }
        val from = cursor?.let { c -> all.indexOfFirst { it.id == c } + 1 } ?: 0
        val page = all.drop(from).take(limit.coerceIn(1, 200))
        PerfResultsPage(page, page.lastOrNull()?.id?.takeIf { from + page.size < all.size })
    }

    fun detail(id: String, maxPoints: Int): PerfResultDetail = synchronized(lock) {
        val s = results[id] ?: throw CameraApiException(ErrorCodes.NOT_FOUND, "No such result.", 404)
        PerfResultDetail(s.result, s.laps, s.line, downsample(s.trace, maxPoints.coerceIn(2, 20_000)))
    }

    fun delete(id: String) {
        synchronized(lock) { results.remove(id) ?: throw CameraApiException(ErrorCodes.NOT_FOUND, "No such result.", 404) }
        publish()
    }

    fun export(id: String, format: PerfExport): String = synchronized(lock) {
        val s = results[id] ?: throw CameraApiException(ErrorCodes.NOT_FOUND, "No such result.", 404)
        val t0 = s.result.startedAt ?: Instant.EPOCH
        when (format) {
            PerfExport.CSV -> buildString {
                append("time_utc,t_s,distance_m,speed_kmh,speed_mph,speed_mps,lat,lon,heading_deg,alt_m,satellites,hdop,g_long,valid\r\n")
                for (p in s.trace) {
                    val at = t0.plusMillis((p.tS * 1000).roundToInt().toLong())
                    append(
                        String.format(
                            Locale.ROOT, "%s,%.3f,%.2f,%.2f,%.2f,%.3f,%.8f,%.8f,%.2f,%.1f,14,0.7,%.3f,1\r\n",
                            ISO_MS.format(at), p.tS, p.distanceM, p.speedMps * 3.6, p.speedMps / Perf.MPH, p.speedMps,
                            p.lat ?: 0.0, p.lon ?: 0.0, p.headingDeg ?: 0.0, p.altM ?: 0.0, p.gLong ?: 0.0,
                        ),
                    )
                }
            }
            PerfExport.VBO -> buildString {
                append("File created on ${VBO_DATE.format(clock())} (simulated camera)\r\n\r\n[header]\r\nsatellites\r\ntime\r\nlatitude\r\nlongitude\r\nvelocity kmh\r\nheading\r\nheight\r\n\r\n")
                append("[column names]\r\nsats time lat long velocity heading height\r\n\r\n[data]\r\n")
                for (p in s.trace) {
                    val at = t0.plusMillis((p.tS * 1000).roundToInt().toLong()).atOffset(ZoneOffset.UTC)
                    append(
                        String.format(
                            Locale.ROOT, "014 %02d%02d%05.2f %+012.5f %+012.5f %07.3f %06.2f %+09.2f\r\n",
                            at.hour, at.minute, at.second + at.nano / 1e9, (p.lat ?: 0.0) * 60, -(p.lon ?: 0.0) * 60,
                            p.speedMps * 3.6, p.headingDeg ?: 0.0, p.altM ?: 0.0,
                        ),
                    )
                }
            }
        }
    }

    private fun resolve(s: TestSetup): TestSetup {
        val preset = s.preset?.takeIf { it != "custom" }?.let { id ->
            PRESETS.firstOrNull { it.preset == id } ?: throw CameraApiException(ErrorCodes.INVALID_VALUE, "unknown preset $id", 400)
        }
        val t = preset ?: s.copy(preset = "custom")
        PerfMath.validate(t)?.let { throw CameraApiException(ErrorCodes.INVALID_VALUE, it, 400) }
        return t
    }

    // ---- history seed: the same drive, run offline with tests armed, dated in the past ----

    private fun seed() {
        val plan = listOf(
            PRESETS[0] to 5L, PRESETS[2] to 5L,
            TestSetup(Perf.ACCEL, "custom", 0.0, 0.0, rollout = true, unit = "mph", endDistanceM = Perf.MILE / 4) to 3L,
            TestSetup(Perf.ACCEL, "custom", 80 * Perf.KMH, 120 * Perf.KMH, unit = "kmh") to 2L,
            PRESETS[1] to 1L,
        )
        for ((test, daysAgo) in plan) {
            val s = Sim()
            s.setup = test
            s.armed = true
            s.rearm()
            val base = clock().minusSeconds(daysAgo * 86_400 + 3_600)
            var saved: Stored? = null
            var t = 0.0
            while (saved == null && t < 200) {
                saved = s.advance(0.1, base.plusMillis((t * 1000).toLong())).firstOrNull()
                t += 0.1
            }
            saved?.let { results[it.result.id] = it }
        }
        // A lap session: line at the start of the circle, three laps.
        val s = Sim()
        val base = clock().minusSeconds(4 * 86_400 + 1_800)
        var t = 0.0
        while (s.drivePhase != DrivePhase.LAPS && t < 300) { s.advance(0.1, base.plusMillis((t * 1000).toLong())); t += 0.1 }
        s.lap.line = LapLine(s.drive.lat, s.drive.lon, s.drive.heading, 30.0)
        s.lap.start()
        var last: Stored? = null
        while (s.lap.laps.size < 3 && t < 600) {
            s.advance(0.1, base.plusMillis((t * 1000).toLong())).lastOrNull()?.let { last = it }
            t += 0.1
        }
        last?.let { results[it.result.id] = it }
    }

    // ---- the simulation ----

    internal enum class DrivePhase { STAND1, ACCEL, CRUISE, BRAKE, STAND2, LAP_IN, LAPS, LAP_OUT, STAND3 }

    internal enum class Phase { WAITING, ARMED, RUNNING }

    internal class Drive {
        var lat = ORIGIN_LAT
        var lon = ORIGIN_LON
        var v = 0.0
        var a = 0.0
        var heading = 90.0
        var alt = 920.0
        var odo = 0.0
        var gLat = 0.0
    }

    private class Fine(val t: Double, val v: Double, val x: Double, val alt: Double, val gLong: Double)

    private class Row(val t: Double, val v: Double, val x: Double, val lat: Double, val lon: Double, val heading: Double, val alt: Double, val gLong: Double)

    internal class Reference(val timeS: Double, val table: List<Pair<Double, Double>>)

    private class Stored(
        val result: PerfResult,
        val trace: List<TracePoint>,
        val laps: List<PerfLap> = emptyList(),
        val line: LapLine? = null,
        val lapTables: Map<Int, List<Pair<Double, Double>>> = emptyMap(),
    )

    private inner class Lap {
        var line: LapLine? = null
        var session = false
        val crossings = mutableListOf<Double>()
        val laps = mutableListOf<PerfLap>()
        val tables = mutableMapOf<Int, List<Pair<Double, Double>>>()
        var reference: Reference? = null
        var resultId: String? = null
        var sessionStart: Instant? = null
        var startOdo = 0.0
        var sessionOdo = 0.0
        var lastAlong: Double? = null
        var current = mutableListOf<Pair<Double, Double>>()
        var maxV = 0.0
        var minV = Double.MAX_VALUE

        fun start() {
            session = true
            crossings.clear(); laps.clear(); tables.clear(); resultId = null; lastAlong = null; current.clear()
        }
    }

    private inner class Sim {
        val drive = Drive()
        var drivePhase = DrivePhase.STAND1
        private var phaseT = 0.0
        private var turned = 0.0
        var t = 0.0
        var setup: TestSetup? = null
        var armed = false
        var phase = Phase.WAITING
        var waitingFor: String? = "stop"
        val lap = Lap()
        private val fine = ArrayDeque<Fine>()
        private val rows = ArrayDeque<Row>()
        private var stillSince: Double? = null
        private var belowSince: Double? = null
        private var tStart = 0.0
        private var tLaunch = 0.0
        private var rolloutPending = false
        private var xStart = 0.0
        private var vStart = 0.0
        private var peakG = 0.0
        private var lastRowT = -1.0
        // Speed statistics (§17.2).
        private var maxV = 0.0
        private var movingT = 0.0
        private var trip = 0.0
        /** Wall time of the latest step, to date results. */
        private var wall: Instant = Instant.EPOCH

        fun resetStats() { maxV = 0.0; movingT = 0.0; trip = 0.0 }

        fun rearm() {
            phase = Phase.WAITING
            stillSince = if (drive.v < STILL) t else null
            belowSince = null
            waitingFor = waiting()
        }

        private fun wallAt(simT: Double): Instant = wall.minusMillis(((t - simT) * 1000).roundToInt().toLong())

        /** Advances [dt] seconds of drive in 10 ms steps; returns what got saved. */
        fun advance(dt: Double, now: Instant): List<Stored> {
            val out = mutableListOf<Stored>()
            val n = (dt / STEP).roundToInt()
            for (i in 1..n) {
                wall = now.minusMillis(((n - i) * STEP * 1000).roundToInt().toLong())
                step()
                testStep()?.let { out += it }
                lapStep()?.let { out += it }
            }
            return out
        }

        private fun next(p: DrivePhase) { drivePhase = p; phaseT = 0.0 }

        private fun step() {
            t += STEP
            phaseT += STEP
            val d = drive
            d.a = 0.0
            d.gLat = 0.0
            when (drivePhase) {
                DrivePhase.STAND1 -> if (phaseT >= 6.0) next(DrivePhase.ACCEL)
                DrivePhase.ACCEL -> {
                    d.a = A0 * (1 - d.v / VMAX)
                    if (d.v >= TOP) { d.a = 0.0; d.v = TOP; next(DrivePhase.CRUISE) }
                }
                DrivePhase.CRUISE -> if (phaseT >= 2.0) next(DrivePhase.BRAKE)
                DrivePhase.BRAKE -> { d.a = -BRAKE; if (d.v <= 0.0) { d.a = 0.0; d.v = 0.0; next(DrivePhase.STAND2) } }
                DrivePhase.STAND2 -> if (phaseT >= 6.0) next(DrivePhase.LAP_IN)
                DrivePhase.LAP_IN -> { d.a = 3.0; if (d.v >= LAP_V) { d.a = 0.0; d.v = LAP_V; turned = 0.0; next(DrivePhase.LAPS) } }
                DrivePhase.LAPS -> {
                    val w = d.v / LAP_R * STEP
                    d.heading = (d.heading + Math.toDegrees(w)).mod(360.0)
                    turned += w
                    d.gLat = -d.v * d.v / LAP_R / Perf.G
                    if (turned >= 2 * Math.PI * LAPS + 0.5) next(DrivePhase.LAP_OUT)
                }
                DrivePhase.LAP_OUT -> { d.a = -5.0; if (d.v <= 0.0) { d.a = 0.0; d.v = 0.0; next(DrivePhase.STAND3) } }
                DrivePhase.STAND3 -> if (phaseT >= 8.0) { next(DrivePhase.STAND1); d.lat = ORIGIN_LAT; d.lon = ORIGIN_LON; d.heading = 90.0; d.alt = 920.0 }
            }
            d.v = max(0.0, d.v + d.a * STEP)
            val dx = d.v * STEP
            d.odo += dx
            if (drivePhase in STRAIGHT) d.alt += GRADE * dx
            val h = Math.toRadians(d.heading)
            d.lat += Math.toDegrees(dx * cos(h) / R_EARTH)
            d.lon += Math.toDegrees(dx * sin(h) / (R_EARTH * cos(Math.toRadians(d.lat))))
            if (d.v > maxV) maxV = d.v
            if (d.v > STILL) movingT += STEP
            trip += dx
            fine.addLast(Fine(t, d.v, d.odo, d.alt, d.a / Perf.G))
            while (fine.isNotEmpty() && fine.first().t < t - KEEP_S) fine.removeFirst()
            if (t - lastRowT >= 0.1 - 1e-9) {
                lastRowT = t
                rows.addLast(Row(t, d.v, d.odo, d.lat, d.lon, d.heading, d.alt, d.a / Perf.G))
                while (rows.isNotEmpty() && rows.first().t < t - KEEP_S) rows.removeFirst()
            }
        }

        private fun waiting(): String? {
            val s = setup ?: return null
            val v = drive.v
            return when {
                s.isStanding -> if (stillSince != null && t - stillSince!! >= 0.3 - 1e-9) null else "stop"
                s.kind == Perf.DECEL -> if (v > s.startSpeedMps + 2 * Perf.KMH) null else "speed_up"
                else -> if (v < s.startSpeedMps - 3 * Perf.KMH) null else "slow_down"
            }
        }

        private fun testStep(): Stored? {
            val s = setup ?: return null
            if (!armed) return null
            val v = drive.v
            val prev = fine.elementAtOrNull(fine.size - 2) ?: return null
            if (s.isStanding) stillSince = if (v < STILL) stillSince ?: t else null
            when (phase) {
                Phase.WAITING, Phase.ARMED -> {
                    val w = waiting()
                    if (w != null && !(phase == Phase.ARMED && armedHolds(s, prev.v))) { phase = Phase.WAITING; waitingFor = w; return null }
                    waitingFor = null
                    val start: Double? = when {
                        phase != Phase.ARMED -> null
                        s.isStanding -> if (v > LAUNCH) launchTime() else null
                        s.kind == Perf.DECEL -> cross(prev, s.startSpeedMps, up = false)
                        else -> cross(prev, s.startSpeedMps, up = true)
                    }
                    if (start == null) { phase = Phase.ARMED; return null }
                    tStart = start
                    tLaunch = start
                    rolloutPending = s.isStanding && s.rollout
                    xStart = odoAt(tStart)
                    vStart = speedAt(tStart)
                    peakG = 0.0
                    phase = Phase.RUNNING
                    belowSince = null
                    return null
                }
                Phase.RUNNING -> {
                    peakG = if (s.kind == Perf.DECEL) min(peakG, drive.a / Perf.G) else max(peakG, drive.a / Perf.G)
                    if (rolloutPending) {
                        // Timing starts once the first foot is covered (drag-strip rollout).
                        val after = timeAtDistance(tLaunch, Perf.FOOT) ?: return null
                        tStart = after
                        xStart = odoAt(after)
                        vStart = speedAt(after)
                        rolloutPending = false
                    }
                    // Aborts (§17.3).
                    val abort = when {
                        t - tStart > 120 -> true
                        s.isStanding -> { belowSince = if (v < STILL) belowSince ?: t else null; belowSince?.let { t - it >= 1.0 } == true }
                        s.kind == Perf.DECEL -> v > s.startSpeedMps + 5 * Perf.KMH
                        else -> v < s.startSpeedMps - 3 * Perf.KMH
                    }
                    if (abort) { rearm(); return null }
                    val end: Double = when {
                        s.endDistanceM != null -> if (drive.odo - xStart >= s.endDistanceM) timeAtDistance(tStart, s.endDistanceM) else null
                        s.kind == Perf.DECEL && s.endSpeedMps <= 0 -> if (v <= 0.0) stopTime(prev) else null
                        s.kind == Perf.DECEL -> cross(prev, s.endSpeedMps, up = false)
                        else -> cross(prev, s.endSpeedMps, up = true)
                    } ?: return null
                    val saved = save(s, end)
                    rearm()
                    return saved
                }
            }
        }

        /** Armed stays armed on the way to the start speed, judged by the step before (so the crossing step counts). */
        private fun armedHolds(s: TestSetup, prevV: Double) = when {
            // A standing start stays armed through creeping and the launch itself.
            s.isStanding -> true
            s.kind == Perf.DECEL -> prevV > s.startSpeedMps
            else -> prevV < s.startSpeedMps
        }

        /** The launch: the speed extrapolated back to 0 along the last step below the still threshold. */
        private fun launchTime(): Double {
            val slow = fine.lastOrNull { it.v < STILL } ?: return t
            val i = fine.indexOf(slow)
            val n = fine.elementAtOrNull(i + 1) ?: return slow.t
            val slope = (n.v - slow.v) / (n.t - slow.t)
            return if (slope > 0) (n.t - n.v / slope).coerceIn(slow.t - 1.0, n.t) else slow.t
        }

        private fun cross(prev: Fine, level: Double, up: Boolean): Double? {
            val v = drive.v
            val crosses = if (up) prev.v < level && v >= level else prev.v > level && v <= level
            if (!crosses || v == prev.v) return null
            return prev.t + (level - prev.v) / (v - prev.v) * (t - prev.t)
        }

        private fun stopTime(prev: Fine): Double = if (prev.v > 0 && drive.a < 0) prev.t + prev.v / -drive.a else t

        private fun speedAt(at: Double): Double = interp(at) { it.v }
        private fun odoAt(at: Double): Double = interp(at) { it.x }
        private fun altAt(at: Double): Double = interp(at) { it.alt }

        private fun interp(at: Double, f: (Fine) -> Double): Double {
            val b = fine.firstOrNull { it.t >= at } ?: return f(fine.last())
            val i = fine.indexOf(b)
            val a = fine.elementAtOrNull(i - 1) ?: return f(b)
            return f(a) + (f(b) - f(a)) * (at - a.t) / (b.t - a.t)
        }

        private fun timeAtDistance(from: Double, dist: Double): Double? {
            val x0 = odoAt(from)
            val b = fine.firstOrNull { it.t > from && it.x - x0 >= dist } ?: return null
            val a = fine.elementAtOrNull(fine.indexOf(b) - 1) ?: return b.t
            val ax = max(a.x, x0)
            val at = max(a.t, from)
            return if (b.x == ax) b.t else at + (x0 + dist - ax) / (b.x - ax) * (b.t - at)
        }

        private fun save(s: TestSetup, end: Double): Stored {
            val decel = s.kind == Perf.DECEL
            val dist = odoAt(end) - xStart
            val mfdd = if (decel) mfdd(vStart) else null
            val rowsIn = rows.filter { it.t >= tStart - 2.0 && it.t <= end + 0.1 }
            val rowTrace = rowsIn.map { r ->
                TracePoint(round3(r.t - tStart), round3(r.v), round2(r.x - xStart), r.lat, r.lon, r.heading, round3(r.gLong), round2(r.alt))
            }
            // Saved the moment the end is reached: close the trace exactly at the end.
            val last = rowsIn.lastOrNull()
            val trace = if (last != null && last.t < end - 1e-6) {
                rowTrace + TracePoint(round3(end - tStart), round3(speedAt(end)), round2(dist), last.lat, last.lon, last.heading, round3(drive.a / Perf.G), round2(altAt(end)))
            } else rowTrace
            val dh = if (dist >= 10) altAt(end) - altAt(tStart) else null
            val start = wallAt(tStart)
            val id = newId(start, if (decel) "d" else "a")
            val time = end - tStart
            val result = PerfResult(
                id = id, kind = s.kind, test = s, startedAt = start,
                localTime = LOCAL.format(start.atZone(zone)),
                timeS = round3(time), distanceM = round2(dist), startSpeedMps = round3(vStart),
                mfddMps2 = mfdd?.let(::round2), peakG = round2(peakG),
                trapSpeedMps = if (s.endDistanceM != null) round3(speedAt(end)) else null,
                elevationChangeM = dh?.let(::round2), slopePct = dh?.let { round2(it / dist * 100) },
                quality = Perf.GOOD, timing = if (s.endDistanceM != null) "gps" else "fused",
                rateHz = 10.0, maxGapS = 0.1, minSatellites = 14, maxHdop = 0.7,
                clips = clipsAt(start, time),
            )
            return Stored(result, trace)
        }

        private fun mfdd(v0: Double): Double? {
            val vb = 0.8 * v0
            val ve = 0.1 * v0
            val tb = fine.firstOrNull { it.t >= tStart && it.v <= vb }?.t ?: return null
            val te = fine.firstOrNull { it.t >= tStart && it.v <= ve }?.t ?: return null
            val sb = odoAt(tb) - xStart
            val se = odoAt(te) - xStart
            return if (se > sb) (vb * vb - ve * ve) / (2 * (se - sb)) else null
        }

        private fun lapStep(): Stored? {
            val l = lap
            if (!l.session) return null
            val line = l.line ?: return null
            // Along-track and cross-track position relative to the line, on a local tangent plane.
            val dy = Math.toRadians(drive.lat - line.lat) * R_EARTH
            val dx = Math.toRadians(drive.lon - line.lon) * R_EARTH * cos(Math.toRadians(line.lat))
            val h = Math.toRadians(line.headingDeg)
            val along = dx * sin(h) + dy * cos(h)
            val across = dx * cos(h) - dy * sin(h)
            val prev = l.lastAlong
            l.lastAlong = along
            if (l.crossings.isNotEmpty()) {
                l.current += (drive.odo - l.startOdo) to (t - l.crossings.last())
                l.maxV = max(l.maxV, drive.v)
                l.minV = min(l.minV, drive.v)
            }
            if (prev == null || !(prev < 0 && along >= 0) || abs(across) > line.widthM / 2) return null
            val tc = t - STEP * along / (along - prev)
            if (l.crossings.isNotEmpty() && tc - l.crossings.last() < 10) return null
            if (l.crossings.isEmpty()) {
                l.sessionStart = wallAt(tc)
                l.sessionOdo = drive.odo
            }
            val saved = if (l.crossings.isNotEmpty()) {
                val n = l.laps.size + 1
                val lapT = tc - l.crossings.last()
                l.tables[n] = listOf(0.0 to 0.0) + l.current
                l.laps += PerfLap(n, round3(lapT), round2(drive.odo - l.startOdo), round3(l.maxV), round3(l.minV), Perf.GOOD, wallAt(l.crossings.last()))
                lapSaved()
            } else null
            l.crossings += tc
            l.startOdo = drive.odo
            l.current = mutableListOf()
            l.maxV = 0.0
            l.minV = Double.MAX_VALUE
            return saved
        }

        private fun lapSaved(): Stored {
            val l = lap
            val start = l.sessionStart ?: wall
            val id = l.resultId ?: newId(start, "l").also { l.resultId = it }
            val t0 = l.crossings.first()
            val trace = rows.filter { it.t >= t0 - 2 }.map { r ->
                TracePoint(round3(r.t - t0), round3(r.v), round2(r.x - l.sessionOdo), r.lat, r.lon, r.heading, round3(r.gLong), round2(r.alt))
            }
            val result = PerfResult(
                id = id, kind = Perf.LAP, startedAt = start, localTime = LOCAL.format(start.atZone(zone)),
                timeS = l.laps.minOf { it.timeS }, distanceM = round2(l.laps.sumOf { it.distanceM }),
                quality = Perf.GOOD, timing = "gps", rateHz = 10.0, maxGapS = 0.1, minSatellites = 14, maxHdop = 0.7,
                laps = l.laps.size, clips = clipsAt(start, l.laps.sumOf { it.timeS }),
            )
            return Stored(result, trace, l.laps.toList(), l.line, l.tables.toMap())
        }

        fun sample(now: Instant): LiveSample {
            val d = drive
            val s = setup
            val run = if (armed && phase == Phase.RUNNING && s != null) RunLive(max(0.0, t - tStart), max(0.0, d.odo - xStart)) else null
            val l = lap
            val lapLive = if (l.session) {
                if (l.crossings.isEmpty()) LapLive(0, 0.0, 0.0, null) else {
                    val elapsed = t - l.crossings.last()
                    val dist = d.odo - l.startOdo
                    val ref = l.reference?.table ?: l.laps.minByOrNull { it.timeS }?.let { l.tables[it.n] }
                    LapLive(l.laps.size + 1, elapsed, dist, ref?.let { elapsed - refTime(it, dist) })
                }
            } else null
            return LiveSample(
                time = now, valid = true, speedMps = round3(d.v), headingDeg = d.heading.takeIf { d.v > 0.5 },
                lat = d.lat, lon = d.lon, satellites = 14, rateHz = 10.0,
                gLong = round3(d.a / Perf.G), gLat = round3(d.gLat), gSource = "accel",
                maxSpeedMps = round3(maxV), avgSpeedMps = round3(if (movingT > 0) trip / movingT else 0.0),
                tripDistanceM = round2(trip), tripTimeS = round2(movingT), run = run, lap = lapLive,
            )
        }

        private fun refTime(table: List<Pair<Double, Double>>, dist: Double): Double {
            val b = table.firstOrNull { it.first >= dist } ?: return table.last().second
            val i = table.indexOf(b)
            val a = table.getOrNull(i - 1) ?: return b.second
            return if (b.first == a.first) b.second else a.second + (b.second - a.second) * (dist - a.first) / (b.first - a.first)
        }

        fun newId(start: Instant, kind: String): String {
            val base = ID_FORMAT.format(start.atOffset(ZoneOffset.UTC)) + "-" + kind
            var id = base
            var n = 2
            while (results.containsKey(id)) id = "$base-${n++}"
            return id
        }
    }

    companion object {
        const val TICK_MS = 100L
        private const val STEP = 0.01
        private const val STILL = 0.3
        private const val LAUNCH = 0.5
        private const val KEEP_S = 150.0
        /** Acceleration at rest and the speed it falls to zero at: v(t) = VMAX·(1 − e^(−A0·t/VMAX)). */
        const val A0 = 6.0
        const val VMAX = 80.0
        val TOP = 230 * Perf.KMH
        const val BRAKE = 9.5
        private const val LAP_V = 20.0
        const val LAP_R = 80.0
        private const val LAPS = 4
        const val GRADE = -0.005
        private const val R_EARTH = 6_371_000.0
        private const val ORIGIN_LAT = 12.8456
        private const val ORIGIN_LON = 77.6603
        private val STRAIGHT = setOf(DrivePhase.ACCEL, DrivePhase.CRUISE, DrivePhase.BRAKE)

        /** The camera's presets (§17.3). */
        val PRESETS = listOf(
            TestSetup(Perf.ACCEL, "0_100_kmh", 0.0, 100 * Perf.KMH, unit = "kmh"),
            TestSetup(Perf.ACCEL, "0_60_mph", 0.0, 60 * Perf.MPH, unit = "mph"),
            TestSetup(Perf.DECEL, "100_0_kmh", 100 * Perf.KMH, 0.0, trigger = "speed", unit = "kmh"),
            TestSetup(Perf.DECEL, "60_0_mph", 60 * Perf.MPH, 0.0, trigger = "speed", unit = "mph"),
        )

        val GPS_MODES = setOf("chip", "gps", "bds", "gps_bds", "glonass", "gps_glonass", "bds_glonass", "gps_bds_glonass")

        /** The closed form of the launch: time to [v] from rest. */
        fun launchTimeTo(v: Double): Double = -VMAX / A0 * kotlin.math.ln(1 - v / VMAX)

        /** The closed form of the launch: distance covered by [t] seconds after it. */
        fun launchDistance(t: Double): Double = VMAX * t - VMAX * VMAX / A0 * (1 - exp(-A0 * t / VMAX))

        private val ID_FORMAT = DateTimeFormatter.ofPattern("yyyyMMdd-HHmmss")
        private val LOCAL = DateTimeFormatter.ofPattern("yyyy-MM-dd'T'HH:mm:ss")
        private val ISO_MS = DateTimeFormatter.ofPattern("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'").withZone(ZoneOffset.UTC)
        private val VBO_DATE = DateTimeFormatter.ofPattern("dd/MM/yyyy '@' HH:mm:ss").withZone(ZoneOffset.UTC)

        private fun round2(v: Double) = (v * 100).roundToInt() / 100.0
        private fun round3(v: Double) = (v * 1000).roundToInt() / 1000.0

        fun <T> downsample(all: List<T>, max: Int): List<T> {
            if (all.size <= max) return all
            return (0 until max).map { i -> all[(i.toLong() * (all.size - 1) / (max - 1)).toInt()] }
        }

    }
}
