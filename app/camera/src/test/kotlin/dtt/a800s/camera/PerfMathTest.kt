package dtt.a800s.camera

import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfCatalog
import dtt.a800s.camera.perf.PerfGps
import dtt.a800s.camera.perf.PerfMath
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.PerfState
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.camera.perf.TracePoint
import org.testng.annotations.Test
import kotlin.math.abs
import kotlin.math.sqrt
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class PerfMathTest {
    private fun near(a: Double, b: Double, tol: Double) = assertTrue(abs(a - b) <= tol, "$a vs $b (±$tol)")

    /** A constant-acceleration run from rest at [a] m/s², 10 Hz, with a 2 s still lead-in and [grade] %. */
    private fun ramp(a: Double, seconds: Double, grade: Double = 0.0, alt0: Double = 100.0): List<TracePoint> {
        val out = mutableListOf<TracePoint>()
        var t = -2.0
        while (t <= seconds + 1e-9) {
            val tt = maxOf(0.0, t)
            val d = 0.5 * a * tt * tt
            out += TracePoint(t, a * tt, d, altM = alt0 + grade / 100 * d)
            t = (t * 10 + 1).let { Math.round(it) / 10.0 }
        }
        return out
    }

    @Test
    fun labelsMatchTheCamera() {
        assertEquals("1/4 mile", PerfMath.distanceLabel(402.336))
        assertEquals("60 ft", PerfMath.distanceLabel(18.288))
        assertEquals("0–400 m", PerfMath.distanceLabel(400.0))
        assertEquals("0–100 km/h", PerfMath.label(TestSetup(Perf.ACCEL, startSpeedMps = 0.0, endSpeedMps = 100 * Perf.KMH, unit = "kmh")))
        assertEquals("60–0 mph", PerfMath.label(TestSetup(Perf.DECEL, startSpeedMps = 60 * Perf.MPH, endSpeedMps = 0.0, unit = "mph")))
    }

    @Test
    fun customRules() {
        assertNull(PerfMath.validate(TestSetup(Perf.ACCEL, startSpeedMps = 0.0, endSpeedMps = 100 * Perf.KMH)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.ACCEL, startSpeedMps = 80 * Perf.KMH, endSpeedMps = 82 * Perf.KMH)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.ACCEL, startSpeedMps = 50 * Perf.KMH, endSpeedMps = 100 * Perf.KMH, rollout = true)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.DECEL, startSpeedMps = 8 * Perf.KMH, endSpeedMps = 0.0)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.DECEL, startSpeedMps = 100 * Perf.KMH, endSpeedMps = 0.0, accelTriggerG = 2.0)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.ACCEL, startSpeedMps = 0.0, endSpeedMps = 400 * Perf.KMH)))
        assertNull(PerfMath.validate(TestSetup(Perf.ACCEL, endDistanceM = 402.336, rollout = true)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.ACCEL, endDistanceM = 5.0)))
        assertNotNull(PerfMath.validate(TestSetup(Perf.DECEL, startSpeedMps = 30.0, endDistanceM = 400.0)))
        // Every catalogue entry is valid.
        PerfCatalog.ALL.forEach { assertNull(PerfMath.validate(it.test), it.id) }
        assertEquals(PerfCatalog.ALL.size, PerfCatalog.ALL.map { it.id }.toSet().size, "unique ids")
    }

    @Test
    fun catalogueGroupsAndMatches() {
        val g = PerfCatalog.grouped(SpeedUnit.MPH)
        assertEquals(listOf(PerfCatalog.Group.ACCELERATION, PerfCatalog.Group.DISTANCE, PerfCatalog.Group.BRAKING), g.map { it.first })
        assertEquals(SpeedUnit.MPH, g[0].second.first().unit, "the owner's unit first")
        assertEquals("quarter_mile", PerfCatalog.match(TestSetup(Perf.ACCEL, "custom", endDistanceM = Perf.MILE / 4))?.id)
        assertEquals("0_100_kmh", PerfCatalog.match(TestSetup(Perf.ACCEL, "0_100_kmh"))?.id)
        val custom = PerfCatalog.custom(PerfCatalog.CustomKind.DISTANCE, 0.0, 1000.0, SpeedUnit.MPH, rollout = true, accelTrigger = false, triggerG = 0.3)
        near(custom.endDistanceM!!, 304.8, 1e-9)
        val brake = PerfCatalog.custom(PerfCatalog.CustomKind.BRAKING, 70.0, 0.0, SpeedUnit.MPH, rollout = false, accelTrigger = true, triggerG = 0.4)
        assertEquals("accel", brake.trigger)
        assertEquals(0.4, brake.accelTriggerG)
        near(brake.startSpeedMps, 70 * Perf.MPH, 1e-9)
    }

    @Test
    fun splitsFromATrace() {
        val tr = ramp(5.0, 12.0)
        val s = PerfMath.speedSplits(tr, listOf(60 * Perf.KMH, 100 * Perf.KMH, 300 * Perf.KMH), SpeedUnit.KMH)
        assertEquals(listOf("0–60 km/h", "0–100 km/h"), s.map { it.label }, "a mark never reached is left out")
        near(s[1].timeS, 100 * Perf.KMH / 5.0, 1e-6)
        val d = PerfMath.distanceSplits(tr, PerfMath.TIMESLIP_M)
        assertEquals(listOf("60 ft", "330 ft", "1/8 mile", "1000 ft"), d.map { it.label }, "12 s at 5 m/s² covers 360 m")
        // Linear interpolation between 10 Hz points: within a few ms of sqrt(2d/a).
        near(d[0].timeS, sqrt(2 * 18.288 / 5.0), 0.01)
        near(d[1].speedMps, 5.0 * sqrt(2 * 100.584 / 5.0), 0.1)
        // After a rollout foot the trace starts at about 2 m/s: still labelled from 0.
        val rolled = tr.filter { it.speedMps >= 2.0 }.map { it.copy(tS = it.tS - 0.4) }
        assertEquals("0–60 km/h", PerfMath.speedSplits(rolled, listOf(60 * Perf.KMH), SpeedUnit.KMH).single().label)
        val marks = PerfMath.speedMarks(tr, SpeedUnit.KMH, decel = false)
        assertEquals(10, marks.size, "every 20 km/h up to 216 km/h")
        // Braking: marks downward.
        val brake = tr.filter { it.tS >= 0 }.map { it.copy(speedMps = 60.0 - it.speedMps) }.filter { it.speedMps >= 0 }
        val b = PerfMath.speedSplits(brake, listOf(100 * Perf.KMH), SpeedUnit.KMH, decel = true)
        assertEquals(1, b.size)
    }

    @Test
    fun powerOnLevelAndUphill() {
        // 1500 kg at 5 m/s², no drag or rolling: P = m·a·v, peak at the end (60 m/s).
        val v = PerfMath.Vehicle(1500.0, cdA = 0.0, crr = 0.0, drivetrainLoss = 0.2)
        val p = assertNotNull(PerfMath.power(ramp(5.0, 12.0), v))
        near(p.peakWheelW, 1500 * 5.0 * 60.0, 1500 * 5.0 * 60.0 * 0.03)
        near(p.peakEngineW, p.peakWheelW / 0.8, 1.0)
        near(p.speedAtPeakMps, 60.0, 0.6)
        assertEquals(0.0, p.gradePct)
        // Uphill 2 %: gravity adds m·g·sinθ·v.
        val up = assertNotNull(PerfMath.power(ramp(5.0, 12.0, grade = 2.0), v))
        near(up.gradePct!!, 2.0, 1e-6)
        assertTrue(up.peakWheelW > p.peakWheelW * 1.03)
        // Drag adds power at speed.
        val drag = assertNotNull(PerfMath.power(ramp(5.0, 12.0), v.copy(cdA = 0.7)))
        near(drag.peakWheelW - p.peakWheelW, 0.5 * 1.225 * 0.7 * 60.0 * 60.0 * 60.0, 3000.0)
        assertNull(PerfMath.power(ramp(5.0, 12.0), v.copy(massKg = 0.0)))
    }

    @Test
    fun levelRoadEstimate() {
        val test = TestSetup(Perf.ACCEL, startSpeedMps = 0.0, endSpeedMps = 100 * Perf.KMH)
        val down = PerfResult("x", Perf.ACCEL, test, timeS = 5.0, slopePct = -1.5)
        val lt = PerfMath.levelTime(down)!!
        assertTrue(lt > 5.0, "downhill helped, the level run is slower: $lt")
        // a = 5.556 m/s²; level a = a − g·sinθ → t = dv / (a − 0.147)
        near(lt, (100 * Perf.KMH) / (100 * Perf.KMH / 5.0 - Perf.G * 0.015 / sqrt(1 + 0.015 * 0.015)), 1e-6)
        assertTrue(PerfMath.downhillAssisted(down))
        assertFalse(PerfMath.isLevel(down, 0.5))
        val brake = PerfResult("y", Perf.DECEL, TestSetup(Perf.DECEL, startSpeedMps = 100 * Perf.KMH, endSpeedMps = 0.0), timeS = 3.0, distanceM = 40.0, slopePct = 2.0)
        assertTrue(PerfMath.levelTime(brake)!! > 3.0, "uphill helped braking")
        assertTrue(PerfMath.levelDistance(brake)!! > 40.0)
        assertNull(PerfMath.levelTime(down.copy(slopePct = null)))
        val q = PerfResult("z", Perf.ACCEL, TestSetup(Perf.ACCEL, endDistanceM = 402.336), timeS = 13.0, distanceM = 402.336, slopePct = 0.0)
        near(PerfMath.levelTime(q)!!, 13.0, 1e-9)
    }

    @Test
    fun qualityTableAndTones() {
        assertEquals(PerfMath.Grade(Perf.GOOD, emptyList()), PerfMath.quality(10.0, 0.1, false, 12, 0.8))
        assertEquals(PerfMath.Grade(Perf.FAIR, listOf("low_rate", "gap")), PerfMath.quality(2.0, 0.5, false, 9, 1.0))
        assertEquals(Perf.POOR, PerfMath.quality(10.0, 0.1, false, 4, 1.0).level)
        assertEquals(Perf.POOR, PerfMath.quality(10.0, 0.1, true, 12, 1.0).level)
        assertEquals(Perf.FAIR, PerfMath.quality(10.0, 0.1, false, 5, 3.0).level)
        assertEquals(PerfMath.Tone.WAITING, PerfMath.tone(PerfState(Perf.WAITING, "stop", gps = PerfGps(fix = "3d", quality = "good"))))
        assertEquals(PerfMath.Tone.POOR, PerfMath.tone(PerfState(Perf.ARMED, gps = PerfGps(fix = "none", quality = "none"))))
        assertEquals(PerfMath.Tone.RUNNING, PerfMath.tone(PerfState(Perf.RUNNING, gps = PerfGps(fix = "3d", quality = "fair"))))
        assertEquals("SLOW DOWN", PerfMath.stateWord(PerfState(Perf.WAITING, "slow_down")))
        assertEquals("Get below 80 km/h", PerfMath.stateHint(PerfState(Perf.WAITING, "slow_down", TestSetup(Perf.ACCEL, startSpeedMps = 80 * Perf.KMH)), SpeedUnit.KMH))
        assertEquals("Launch when ready", PerfMath.stateHint(PerfState(Perf.ARMED, test = TestSetup(Perf.ACCEL)), SpeedUnit.KMH))
    }

    @Test
    fun air() {
        // ISA sea level: 15 °C, 1013.25 hPa, dry → 1.225 kg/m³, density altitude ≈ 0.
        val rho = PerfMath.airDensity(15.0, 1013.25, 0.0)
        near(rho, 1.225, 0.001)
        near(PerfMath.densityAltitude(rho), 0.0, 10.0)
        // Hot and humid air is thinner: a positive density altitude and a correction above 1.
        val hot = PerfMath.airDensity(35.0, 1000.0, 70.0)
        assertTrue(PerfMath.densityAltitude(hot) in 900.0..1100.0)
        assertTrue(PerfMath.saeCorrection(35.0, 1000.0, 70.0) > 1.0)
        near(PerfMath.saeCorrection(25.0, 990.0, 0.0), 1.0, 1e-3)
        near(PerfMath.pressureAltitude(1013.25), 0.0, 1e-6)
    }
}
