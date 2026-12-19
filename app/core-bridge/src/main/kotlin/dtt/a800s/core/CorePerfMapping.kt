package dtt.a800s.core

import dtt.a800s.camera.perf.ClipRange
import dtt.a800s.camera.perf.LapLine
import dtt.a800s.camera.perf.LapLive
import dtt.a800s.camera.perf.LiveSample
import dtt.a800s.camera.perf.PerfAccel
import dtt.a800s.camera.perf.PerfGps
import dtt.a800s.camera.perf.PerfLap
import dtt.a800s.camera.perf.PerfLapState
import dtt.a800s.camera.perf.PerfPreset
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.PerfResultDetail
import dtt.a800s.camera.perf.PerfResultsPage
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.RunLive
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.camera.perf.TracePoint
import uniffi.dtt_core.ClipRange as CoreClipRange
import uniffi.dtt_core.Lap as CoreLap
import uniffi.dtt_core.LapLine as CoreLapLine
import uniffi.dtt_core.LiveSample as CoreLiveSample
import uniffi.dtt_core.PerformanceSection as CorePerformance
import uniffi.dtt_core.Preset as CorePreset
import uniffi.dtt_core.ResultDetail as CoreResultDetail
import uniffi.dtt_core.ResultSummary as CoreResultSummary
import uniffi.dtt_core.ResultsPage as CoreResultsPage
import uniffi.dtt_core.TestSetup as CoreTestSetup
import uniffi.dtt_core.TracePoint as CoreTracePoint

/**
 * Pure mapping of the Performance records of dtt-core (API §17) to the app's model, both ways
 * for test setups and lap lines. No native calls, so it runs in JVM unit tests.
 */
object CorePerfMapping {

    fun section(p: CorePerformance): PerfState = PerfState(
        state = p.state ?: "unavailable",
        waitingFor = p.waitingFor,
        test = p.test?.let(::test),
        gps = p.gps?.let { g ->
            PerfGps(
                rateHz = g.rateHz, fix = g.fix, satellites = g.satellites?.toInt(), quality = g.quality, mode = g.mode,
                used = buildMap {
                    g.used?.gps?.let { put("gps", it.toInt()) }
                    g.used?.glonass?.let { put("glonass", it.toInt()) }
                    g.used?.galileo?.let { put("galileo", it.toInt()) }
                    g.used?.bds?.let { put("bds", it.toInt()) }
                },
            )
        },
        accel = p.accel?.let { PerfAccel(it.state, it.rangeG, it.rateHz, it.axisLearned ?: false) },
        lap = p.lap?.let { l ->
            PerfLapState(
                state = l.state ?: "off", line = l.line?.let(::line), laps = l.laps?.toInt() ?: 0,
                lastLapS = l.lastLapS, bestLapS = l.bestLapS, referenceLapS = l.referenceLapS, reference = l.reference,
            )
        },
        lastResultId = p.lastResultId,
    )

    fun test(t: CoreTestSetup): TestSetup = TestSetup(
        kind = t.kind, preset = t.preset, startSpeedMps = t.startSpeedMps, endSpeedMps = t.endSpeedMps, rollout = t.rollout,
        trigger = t.trigger, accelTriggerG = t.accelTriggerG, unit = t.unit, endDistanceM = t.endDistanceM,
    )

    fun test(t: TestSetup): CoreTestSetup = CoreTestSetup(
        t.kind, t.preset, t.startSpeedMps, t.endSpeedMps, t.rollout, t.trigger, t.accelTriggerG, t.unit, t.endDistanceM,
    )

    fun line(l: CoreLapLine): LapLine = LapLine(l.lat, l.lon, l.headingDeg, l.widthM)

    fun line(l: LapLine): CoreLapLine = CoreLapLine(l.lat, l.lon, l.headingDeg, l.widthM)

    fun preset(p: CorePreset): PerfPreset = PerfPreset(p.id, p.label, test(p.test))

    fun sample(s: CoreLiveSample): LiveSample = LiveSample(
        time = CoreMapping.instant(s.time), valid = s.valid, speedMps = s.speedMps, headingDeg = s.headingDeg,
        lat = s.lat, lon = s.lon, satellites = s.satellites?.toInt(), rateHz = s.rateHz,
        gLong = s.gLong, gLat = s.gLat, gSource = s.gSource,
        maxSpeedMps = s.maxSpeedMps, avgSpeedMps = s.avgSpeedMps, tripDistanceM = s.tripDistanceM, tripTimeS = s.tripTimeS,
        run = s.run?.let { RunLive(it.elapsedS, it.distanceM) },
        lap = s.lap?.let { LapLive(it.lap.toInt(), it.elapsedS, it.distanceM, it.deltaS) },
    )

    fun result(r: CoreResultSummary): PerfResult = PerfResult(
        id = r.id, kind = r.kind, test = r.test?.let(::test), startedAt = CoreMapping.instant(r.startedAt), localTime = r.localTime,
        timeS = r.timeS, distanceM = r.distanceM, startSpeedMps = r.startSpeedMps, mfddMps2 = r.mfddMps2,
        correctedDistanceM = r.correctedDistanceM, peakG = r.peakG, trapSpeedMps = r.trapSpeedMps,
        elevationChangeM = r.elevationChangeM, slopePct = r.slopePct, quality = r.quality, qualityNotes = r.qualityNotes,
        timing = r.timing, rateHz = r.rateHz, maxGapS = r.maxGapS, minSatellites = r.minSatellites?.toInt(), maxHdop = r.maxHdop,
        laps = r.laps?.toInt(), clips = r.clips.map(::clip),
    )

    fun clip(c: CoreClipRange): ClipRange = ClipRange(c.clipId, c.clipFromS, c.clipToS, c.resultFromS)

    fun page(p: CoreResultsPage): PerfResultsPage = PerfResultsPage(p.items.map(::result), p.nextCursor)

    fun detail(d: CoreResultDetail): PerfResultDetail = PerfResultDetail(
        result = result(d.summary), laps = d.lapsList.map(::lap), line = d.line?.let(::line), trace = d.trace.map(::point),
    )

    fun lap(l: CoreLap): PerfLap = PerfLap(
        l.n.toInt(), l.timeS, l.distanceM, l.maxSpeedMps, l.minSpeedMps, l.quality, CoreMapping.instant(l.startedAt),
    )

    fun point(p: CoreTracePoint): TracePoint = TracePoint(p.tS, p.speedMps, p.distanceM, p.lat, p.lon, p.headingDeg, p.gLong, p.altM)
}
