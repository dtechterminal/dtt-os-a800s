package dtt.a800s

import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.trips.TripPeriod
import dtt.a800s.ui.trips.TripsRepository
import dtt.a800s.ui.trips.TripsViewModel
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

@OptIn(ExperimentalCoroutinesApi::class)
class TripsViewModelTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    /** The real camera's logs take a minute or more to download: a period change meanwhile must not read as "no trips". */
    @Test
    fun periodChangeWhileLoadingKeepsTheSpinner() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        val gate = CompletableDeferred<Unit>()
        val slow = object : CameraRepository by rig.fake {
            override suspend fun gpsTrack(name: String): List<GpsLines.Line.Point> {
                gate.await()
                return rig.fake.gpsTrack(name)
            }
        }
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        val vm = TripsViewModel(TripsRepository(slow, rig.manager, backgroundScope), rig.manager, rig.clock)
        advanceTimeBy(100)
        assertTrue(vm.ui.value.loading)
        vm.setPeriod(TripPeriod.YEAR)
        assertTrue(vm.ui.value.loading, "still downloading")
        gate.complete(Unit)
        // Trips are worked out on Dispatchers.Default (a real thread): wait for it in real time.
        for (i in 0 until 500) {
            runCurrent()
            if (!vm.ui.value.loading) break
            Thread.sleep(10)
        }
        assertFalse(vm.ui.value.loading)
        assertTrue(vm.ui.value.trips.isNotEmpty())
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }

    /** A reconnect redoes the trips without fetching the unchanged logs again. */
    @Test
    fun unchangedLogsAreFetchedOnce() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = TestRig(this)
        rig.pairDirectly()
        val fetched = mutableListOf<String>()
        val counting = object : CameraRepository by rig.fake {
            override suspend fun gpsTrack(name: String): List<GpsLines.Line.Point> = rig.fake.gpsTrack(name).also { fetched += name }
        }
        val trips = TripsRepository(counting, rig.manager, backgroundScope)
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        val first = trips.trips()
        val logs = rig.fake.gpsLogs().size
        assertEquals(logs, fetched.size)
        rig.manager.release(Want.UI)
        advanceTimeBy(20_000)
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        assertEquals(first.map { it.start }, trips.trips().map { it.start })
        assertEquals(logs, fetched.size, "nothing fetched again")
        rig.manager.release(Want.UI)
        advanceUntilIdle()
    }
}
