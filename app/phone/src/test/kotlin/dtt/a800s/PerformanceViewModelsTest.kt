package dtt.a800s

import dtt.a800s.camera.perf.LiveSample
import dtt.a800s.camera.perf.Perf
import dtt.a800s.camera.perf.PerfCatalog
import dtt.a800s.camera.perf.PerfGps
import dtt.a800s.camera.perf.PerfResult
import dtt.a800s.camera.perf.SpeedUnit
import dtt.a800s.camera.perf.TestSetup
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.perf.GarageViewModel
import dtt.a800s.ui.perf.HistoryFilter
import dtt.a800s.ui.perf.InMemoryPerfStore
import dtt.a800s.ui.perf.PerfFormat
import dtt.a800s.ui.perf.PerfHistoryViewModel
import dtt.a800s.ui.perf.PerfLapsViewModel
import dtt.a800s.ui.perf.PerfResultViewModel
import dtt.a800s.ui.perf.PerfTestsViewModel
import dtt.a800s.ui.perf.PerformanceViewModel
import dtt.a800s.ui.perf.Vehicle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.nio.file.Files
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The Performance screens' view models against the simulated camera (API §17). */
@OptIn(ExperimentalCoroutinesApi::class)
class PerformanceViewModelsTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private suspend fun TestScope.connected(): TestRig {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        return rig
    }

    @Test
    fun theHoldReopensTheStreamWithSamplesAndTheReleaseStopsThem() = runTest {
        val rig = connected()
        val got = mutableListOf<LiveSample>()
        backgroundScope.launch { rig.manager.performance.collect { got += it } }
        advanceTimeBy(1_000)
        assertTrue(got.isEmpty(), "no samples without a hold")
        assertEquals(Perf.INACTIVE, rig.manager.state.value?.performance?.state)
        rig.manager.holdPerformance(true)
        advanceTimeBy(2_000)
        assertTrue(got.size >= 15, "about 10 a second: ${got.size}")
        assertEquals(Perf.IDLE, rig.manager.state.value?.performance?.state)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value, "the link stayed up across the reopen")
        rig.manager.holdPerformance(false)
        advanceTimeBy(500)
        val n = got.size
        advanceTimeBy(2_000)
        assertEquals(n, got.size)
        assertEquals(Perf.INACTIVE, rig.manager.state.value?.performance?.state)
    }

    @Test
    fun dashboardArmsRunsAndShowsTheResult() = runTest {
        val rig = connected()
        val vm = PerformanceViewModel(rig.manager, rig.fake, InMemoryPerfStore())
        advanceTimeBy(500)
        assertTrue(vm.ui.value.connected)
        assertNotNull(vm.ui.value.sample, "the dashboard holds performance mode")
        assertEquals("No test chosen", vm.ui.value.testLabel)
        vm.arm()
        advanceTimeBy(300)
        assertEquals("0–100 km/h", vm.ui.value.testLabel, "arming without a test uses the first preset")
        assertTrue(vm.ui.value.armed)
        assertTrue(vm.ui.value.word in setOf("READY", "STOP"), vm.ui.value.word)
        // The simulated drive launches after standing 6 s; 0–100 takes under 6 s.
        advanceTimeBy(15_000)
        runCurrent()
        val last = assertNotNull(vm.ui.value.last)
        assertEquals("0–100 km/h", PerfFormat.title(last))
        assertTrue(last.timeS!! in 5.0..6.5)
        assertTrue(vm.ui.value.peakG > 0.3)
        assertTrue(vm.ui.value.gTrail.size <= PerformanceViewModel.TRAIL)
        vm.cancel()
        advanceTimeBy(300)
        assertFalse(vm.ui.value.armed)
        vm.setUnit(SpeedUnit.MPH)
        runCurrent()
        assertEquals(SpeedUnit.MPH, vm.ui.value.unit)
    }

    @Test
    fun cameraErrorsReadInTheCamerasWords() = runTest {
        val rig = connected()
        val laps = PerfLapsViewModel(rig.manager, rig.fake, InMemoryPerfStore())
        val said = mutableListOf<String>()
        backgroundScope.launch { laps.messages.collect { said += it } }
        laps.start()
        advanceTimeBy(200)
        assertEquals(listOf("Set the start line first"), said)
    }

    @Test
    fun testPickerSetsCatalogueAndCustomTests() = runTest {
        val rig = connected()
        val vm = PerfTestsViewModel(rig.manager, rig.fake, InMemoryPerfStore())
        val said = mutableListOf<String>()
        backgroundScope.launch { vm.messages.collect { said += it } }
        vm.choose(PerfCatalog.byId("quarter_mile")!!)
        advanceTimeBy(200)
        val t = assertNotNull(rig.manager.state.value?.performance?.test)
        assertEquals(Perf.MILE / 4, t.endDistanceM)
        assertEquals("quarter_mile", vm.ui.value.currentId)
        // A braking test starting below 10 km/h is refused on the phone, before the camera.
        vm.edit { it.copy(kind = PerfCatalog.CustomKind.BRAKING) }
        runCurrent()
        assertEquals(100, vm.ui.value.form.from, "a new kind starts from sensible numbers")
        vm.edit { it.copy(from = 5) }
        runCurrent()
        assertNotNull(vm.ui.value.problem)
        vm.chooseCustom()
        advanceTimeBy(200)
        assertEquals(1, said.size)
        assertEquals(Perf.MILE / 4, rig.manager.state.value?.performance?.test?.endDistanceM, "unchanged")
        vm.edit { it.copy(from = 120, accelTrigger = true, triggerG = 0.5) }
        vm.chooseCustom()
        advanceTimeBy(200)
        val b = rig.manager.state.value?.performance?.test!!
        assertEquals(Perf.DECEL, b.kind)
        assertEquals("accel", b.trigger)
        assertEquals("120–0 km/h", vm.ui.value.customLabel)
    }

    @Test
    fun historyFiltersAndTrends() = runTest {
        val rig = connected()
        val vm = PerfHistoryViewModel(rig.fake, rig.manager, InMemoryPerfStore())
        advanceTimeBy(300)
        assertEquals(6, vm.ui.value.items.size)
        vm.setFilter(HistoryFilter.BRAKING)
        runCurrent()
        assertEquals(listOf(Perf.DECEL), vm.ui.value.shown.map { it.kind })
        vm.setFilter(HistoryFilter.DISTANCE)
        runCurrent()
        assertEquals(listOf("1/4 mile"), vm.ui.value.shown.map(PerfFormat::title))
        vm.setFilter(HistoryFilter.LAPS)
        runCurrent()
        assertEquals(3, vm.ui.value.shown.single().laps)
        vm.setFilter(HistoryFilter.ALL)
        runCurrent()
        assertEquals(6, vm.ui.value.trends.size, "one label per seeded run")
    }

    @Test
    fun resultShowsTimeslipPowerAndExportsAndDeletes() = runTest {
        val rig = connected()
        val store = InMemoryPerfStore()
        val quarter = rig.fake.performanceResults(50, null).items.first { it.test?.endDistanceM != null }
        val dir = Files.createTempDirectory("perf").toFile()
        val vm = PerfResultViewModel(quarter.id, rig.fake, rig.manager, store, dir)
        advanceTimeBy(300)
        val ui = vm.ui.value
        assertNotNull(ui.detail)
        assertEquals(listOf("60 ft", "330 ft", "1/8 mile", "1000 ft", "1/4 mile"), ui.timeslip.map { it.label })
        assertTrue(ui.speedSplits.isNotEmpty())
        assertNull(ui.power, "no car in the garage")
        store.save(Vehicle("car", "Test car", massKg = 1400.0))
        advanceTimeBy(100)
        val p = assertNotNull(vm.ui.value.power)
        assertTrue(p.peakEngineW > p.peakWheelW)
        val shared = mutableListOf<dtt.a800s.ui.perf.ShareFile>()
        backgroundScope.launch { vm.share.collect { shared += it } }
        vm.export(dtt.a800s.camera.perf.PerfExport.CSV)
        advanceTimeBy(200)
        // The file is written on Dispatchers.IO (a real thread): wait in real time.
        for (i in 0 until 200) { runCurrent(); if (shared.isNotEmpty()) break; Thread.sleep(10) }
        val f = shared.single()
        assertEquals("text/csv", f.mime)
        assertTrue(f.file.readText().startsWith("time_utc,"))
        vm.delete()
        advanceTimeBy(200)
        assertTrue(vm.ui.value.deleted)
        assertTrue(rig.fake.performanceResults(50, null).items.none { it.id == quarter.id })
        dir.deleteRecursively()
    }

    @Test
    fun garageValidatesSavesAndSelects() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val store = InMemoryPerfStore()
        var n = 0
        val vm = GarageViewModel(store) { "v${++n}" }
        vm.add()
        assertFalse(vm.save(), "no name")
        vm.change { it.copy(name = "Hatch", mass = "90") }
        assertFalse(vm.save(), "too light")
        vm.change { it.copy(mass = "1250", intake = "turbo", drivetrain = "fwd") }
        assertTrue(vm.save())
        vm.add()
        vm.change { it.copy(name = "Coupe", mass = "1600") }
        assertTrue(vm.save())
        runCurrent()
        assertEquals(listOf("Hatch", "Coupe"), vm.ui.value.vehicles.map { it.name })
        assertEquals("v1", vm.ui.value.selected, "the first car is used until another is chosen")
        assertEquals("1250 kg · FWD · Turbo", store.vehicles.value.first().summary)
        vm.select(store.vehicles.value[1])
        runCurrent()
        assertEquals("v2", vm.ui.value.selected)
        vm.edit(store.vehicles.value[1])
        vm.delete()
        runCurrent()
        assertEquals("v1", vm.ui.value.selected)
    }

    @Test
    fun formatting() {
        assertEquals("1:23.46", PerfFormat.lap(83.456))
        assertEquals("45.60", PerfFormat.lap(45.6))
        assertEquals("+0.25", PerfFormat.delta(0.25))
        assertEquals("+0.00", PerfFormat.delta(-0.001), "no minus zero")
        assertEquals("0.25 mi", PerfFormat.distance(402.336, SpeedUnit.MPH))
        assertEquals("40.6 m", PerfFormat.distance(40.6, SpeedUnit.KMH))
        assertEquals("14 sats · 10 Hz · 3D", PerfFormat.gps(PerfGps(10.0, "3d", 14, Perf.GOOD)))
        assertEquals("No fix", PerfFormat.gps(PerfGps(1.0, "none", 0, "none")))
        val r = PerfResult("x", Perf.ACCEL, TestSetup(Perf.ACCEL, startSpeedMps = 0.0, endSpeedMps = 60 * Perf.MPH, unit = "mph"), timeS = 4.567)
        assertEquals("0–60 mph", PerfFormat.title(r))
        assertEquals("4.57 s", PerfFormat.headline(r))
        assertEquals("Lap session", PerfFormat.title(r.copy(kind = Perf.LAP)))
    }
}
