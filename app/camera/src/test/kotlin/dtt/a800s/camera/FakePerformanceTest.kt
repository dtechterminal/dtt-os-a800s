package dtt.a800s.camera

import dtt.a800s.camera.fake.FakeCameraRepository
import dtt.a800s.camera.fake.FakePerformance
import dtt.a800s.camera.perf.LiveSample
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfExport
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.TestSetup
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.time.Instant
import java.time.ZoneId
import kotlin.math.abs
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The simulated Performance service follows API §17 closely enough for the screens and tests. */
class FakePerformanceTest {
    private val now = Instant.parse("2026-12-17T13:30:00Z")
    private val zone = ZoneId.of("Asia/Kolkata")

    private fun TestScope.service(seed: Boolean = false) =
        FakePerformance(backgroundScope, { now.plusMillis(testScheduler.currentTime) }, zone, seedHistory = seed)

    /** Arms [t] and drives until a result is saved (or [maxS] seconds pass). */
    private fun TestScope.runUntilResult(p: FakePerformance, t: TestSetup, maxS: Int = 200): PerfResult? {
        val got = mutableListOf<PerfResult>()
        backgroundScope.launch { p.saved.collect { got += it } }
        runCurrent()
        p.arm(t)
        var s = 0
        while (got.isEmpty() && s < maxS * 10) {
            advanceTimeBy(FakePerformance.TICK_MS)
            runCurrent()
            s++
        }
        p.cancel()
        return got.firstOrNull()
    }

    private fun near(a: Double, b: Double, tol: Double) = assertTrue(abs(a - b) <= tol, "$a vs $b (±$tol)")

    @Test
    fun zeroToHundredMatchesTheDrive() = runTest {
        val p = service()
        val r = assertNotNull(runUntilResult(p, FakePerformance.PRESETS[0]))
        near(r.timeS!!, FakePerformance.launchTimeTo(100 * Perf.KMH), 0.02)
        near(r.distanceM!!, FakePerformance.launchDistance(FakePerformance.launchTimeTo(100 * Perf.KMH)), 0.2)
        assertEquals(Perf.GOOD, r.quality)
        // The straight falls 0.5 %.
        near(r.slopePct!!, FakePerformance.GRADE * 100, 0.05)
        assertTrue(r.elevationChangeM!! < 0)
        assertNull(r.trapSpeedMps)
        assertEquals(Perf.ACCEL, r.kind)
    }

    @Test
    fun quarterMileWithRolloutAndTrapSpeed() = runTest {
        val p = service()
        val q = TestSetup(Perf.ACCEL, "custom", rollout = true, unit = "mph", endDistanceM = Perf.MILE / 4)
        val r = assertNotNull(runUntilResult(p, q))
        // Times from rest on the closed form: launch to the foot, launch to the foot + quarter mile.
        fun tAt(x: Double): Double {
            var lo = 0.0
            var hi = 60.0
            repeat(80) { val m = (lo + hi) / 2; if (FakePerformance.launchDistance(m) < x) lo = m else hi = m }
            return lo
        }
        val tEnd = tAt(Perf.MILE / 4 + Perf.FOOT)
        near(r.timeS!!, tEnd - tAt(Perf.FOOT), 0.03)
        near(r.distanceM!!, Perf.MILE / 4, 0.3)
        val trap = FakePerformance.VMAX * (1 - kotlin.math.exp(-FakePerformance.A0 * tEnd / FakePerformance.VMAX))
        near(r.trapSpeedMps!!, trap, 0.1)
        assertEquals("gps", r.timing)
    }

    @Test
    fun hundredToZeroWithMfdd() = runTest {
        val p = service()
        val r = assertNotNull(runUntilResult(p, FakePerformance.PRESETS[2]))
        val v0 = 100 * Perf.KMH
        near(r.timeS!!, v0 / FakePerformance.BRAKE, 0.02)
        near(r.distanceM!!, v0 * v0 / (2 * FakePerformance.BRAKE), 0.2)
        near(r.mfddMps2!!, FakePerformance.BRAKE, 0.1)
        assertTrue(r.peakG!! < -0.9)
    }

    @Test
    fun statesFollowTheTest() = runTest {
        val p = service()
        val seen = mutableListOf<String>()
        backgroundScope.launch { p.state.collect { if (seen.lastOrNull() != it.state) seen += it.state } }
        runCurrent()
        runUntilResult(p, FakePerformance.PRESETS[0])
        assertEquals(listOf(Perf.INACTIVE, Perf.WAITING, Perf.ARMED, Perf.RUNNING, Perf.DONE), seen.take(5))
        // After cancel nothing holds performance mode.
        advanceTimeBy(500)
        runCurrent()
        assertEquals(Perf.INACTIVE, p.state.value.state)
    }

    @Test
    fun liveSamplesOnlyWhileListening() = runTest {
        val p = service()
        val got = mutableListOf<LiveSample>()
        backgroundScope.launch { p.samples.collect { got += it } }
        advanceTimeBy(1_000)
        assertTrue(got.isEmpty(), "inactive: no samples")
        p.listen(true)
        advanceTimeBy(1_050)
        assertEquals(10, got.size, "10 per second")
        assertEquals(10.0, got.last().rateHz)
        assertEquals(Perf.IDLE, p.state.value.state)
        p.listen(false)
        advanceTimeBy(1_000)
        assertEquals(10, got.size)
    }

    @Test
    fun customRulesAreTheCamerasRules() = runTest {
        val p = service()
        val e = assertFailsWith<CameraApiException> { p.setTest(TestSetup(Perf.ACCEL, "custom", 80 * Perf.KMH, 82 * Perf.KMH)) }
        assertEquals(ErrorCodes.INVALID_VALUE, e.code)
        assertFailsWith<CameraApiException> { p.setTest(TestSetup(Perf.ACCEL, "custom", 10.0, 0.0, endDistanceM = 400.0)) }
        assertFailsWith<CameraApiException> { p.setGpsMode("galileo") }
        val t = p.setTest(TestSetup("", "0_60_mph"))
        assertEquals(60 * Perf.MPH, t.endSpeedMps)
        assertEquals(4, p.presets().size)
    }

    @Test
    fun lapSessionTimesLapsAndSavesOneResult() = runTest {
        val p = service()
        val saved = mutableListOf<PerfResult>()
        backgroundScope.launch { p.saved.collect { saved += it } }
        p.listen(true)
        // Into the circle: stand 6, launch, cruise, brake, stand 6, lap-in; about 55 s.
        advanceTimeBy(56_000)
        runCurrent()
        assertFailsWith<CameraApiException> { p.lapStart() }.also { assertEquals(ErrorCodes.NO_LINE, it.code) }
        p.lineSet(null, null)
        p.lapStart()
        advanceTimeBy(80_000)
        runCurrent()
        val lap = p.state.value.lap!!
        assertTrue(lap.laps >= 2, "${lap.laps} laps")
        val circle = 2 * Math.PI * FakePerformance.LAP_R / 20.0
        near(lap.bestLapS!!, circle, 0.05)
        val id = p.lapStop()
        assertNotNull(id)
        assertTrue(saved.all { it.id == id }, "one result, saved after each lap")
        val d = p.detail(id, 2000)
        assertEquals(lap.laps, d.laps.size)
        assertNotNull(d.line)
        p.listen(false)
    }

    @Test
    fun historyIsSeededPagedExportedAndDeleted() = runTest {
        val p = service(seed = true)
        val all = p.list(200, null).items
        assertEquals(6, all.size)
        assertTrue(all.zipWithNext().all { (a, b) -> a.startedAt!! >= b.startedAt!! }, "newest first")
        assertEquals(1, all.count { it.kind == Perf.LAP })
        val first = p.list(4, null)
        assertEquals(4, first.items.size)
        val rest = p.list(4, first.nextCursor)
        assertEquals(2, rest.items.size)
        assertNull(rest.nextCursor)
        val id = all.first { it.kind == Perf.ACCEL }.id
        val d = p.detail(id, 20)
        assertTrue(d.trace.size <= 20 && d.trace.first().tS < 0, "downsampled, with the lead-in")
        val csv = p.export(id, PerfExport.CSV)
        assertTrue(csv.startsWith("time_utc,t_s,distance_m,"))
        assertTrue(p.export(id, PerfExport.VBO).contains("[data]\r\n"))
        p.delete(id)
        assertEquals(ErrorCodes.NOT_FOUND, assertFailsWith<CameraApiException> { p.detail(id, 10) }.code)
    }

    @Test
    fun theRepositoryCarriesSectionSamplesAndResultEvents() = runTest {
        val cam = FakeCameraRepository(
            TestFrames, backgroundScope, clock = { now.plusMillis(testScheduler.currentTime) }, zone = zone,
            config = FakeCameraRepository.Config(latencyMs = 0, simulateDriving = false, startInPairingMode = true),
        ).also { it.bind(LinkBinding(networkHandle = 1)) }
        val b = cam.pairFinish(cam.pairStart("Pixel", PairingPassword.Code(cam.display.value.code!!)))
        assertTrue(cam.pressApprove())
        cam.pairConfirm(b)
        cam.bind(LinkBinding(1, credentials = b.credentials))
        assertTrue(Feature.PERFORMANCE in cam.hello().features)
        val updates = mutableListOf<CameraUpdate>()
        val job = backgroundScope.launch { cam.events(performance = true).collect { updates += it } }
        runCurrent()
        cam.performanceArm(FakePerformance.PRESETS[0])
        advanceTimeBy(20_000)
        runCurrent()
        assertTrue(updates.filterIsInstance<CameraUpdate.Performance>().size > 100)
        val ev = updates.filterIsInstance<CameraUpdate.Event>().map { it.event }.filterIsInstance<CameraEvent.PerformanceResult>()
        assertEquals(1, ev.size)
        assertEquals(ev.single().resultId, updates.last().state.performance?.lastResultId)
        cam.performanceCancel()
        job.cancel()
        // A plain stream gets no samples.
        val plain = mutableListOf<CameraUpdate>()
        val job2 = backgroundScope.launch { cam.events().collect { plain += it } }
        advanceTimeBy(2_000)
        assertTrue(plain.filterIsInstance<CameraUpdate.Performance>().isEmpty())
        job2.cancel()
    }
}
