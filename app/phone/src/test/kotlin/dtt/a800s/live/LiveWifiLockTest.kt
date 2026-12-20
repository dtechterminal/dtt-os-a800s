package dtt.a800s.live

import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import dtt.a800s.TestRig
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LiveFrame
import dtt.a800s.car.RearViewFeed
import dtt.a800s.connection.Want
import dtt.a800s.ui.live.LiveViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.transformWhile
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
import java.io.IOException
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The live video Wi-Fi lock: counted, released on every way a stream ends, logged (app/README.md). */
@OptIn(ExperimentalCoroutinesApi::class)
class LiveWifiLockTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    /** The platform side: counts calls, and can refuse. */
    private class FakeLocks(var refuse: Boolean = false) : WifiLocks {
        var acquires = 0
        var releases = 0
        var held = false
        override fun acquire(): String {
            if (refuse) throw SecurityException("WAKE_LOCK")
            check(!held) { "acquired twice" }
            acquires++
            held = true
            return "low latency"
        }
        override fun release() {
            releases++
            held = false
        }
        override fun conditions() = "screen on, app in the foreground"
    }

    private class Rig {
        val platform = FakeLocks()
        val log = mutableListOf<String>()
        var now = 0L
        val lock = LiveWifiLock(platform, { now }, { log += "I $it" }, { m, _ -> log += "W $m" })
    }

    @Test
    fun countsHoldersAndTakesThePlatformLockOnce() {
        val r = Rig()
        val phone = r.lock.acquire("phone live")
        val car = r.lock.acquire("car live")
        assertEquals(1, r.platform.acquires)
        assertTrue(r.lock.isHeld)
        assertEquals(listOf("phone live", "car live"), r.lock.holders)

        phone.close()
        assertTrue(r.platform.held, "the car still plays")
        assertEquals(0, r.platform.releases)

        r.now = 75_000
        car.close()
        assertFalse(r.platform.held)
        assertFalse(r.lock.isHeld)
        assertEquals(1, r.platform.releases)
        assertEquals(
            listOf(
                "I acquired (low latency) for phone live; screen on, app in the foreground",
                "I car live also holds it (2 holders: phone live, car live)",
                "I phone live stopped; still held for car live",
                "I released after 75 s: car live stopped",
            ),
            r.log,
        )

        // Again from nothing: a fresh acquire.
        r.lock.acquire("phone live").close()
        assertEquals(2, r.platform.acquires)
        assertEquals(2, r.platform.releases)
    }

    @Test
    fun aHoldClosesOnceAndReleaseAllLeavesNothingBehind() {
        val r = Rig()
        val a = r.lock.acquire("a")
        val b = r.lock.acquire("b")
        a.close()
        a.close() // twice: must not take b's share
        assertTrue(r.platform.held)
        assertEquals(listOf("b"), r.lock.holders)

        r.lock.releaseAll("camera link down")
        assertFalse(r.platform.held)
        assertEquals(1, r.platform.releases)
        assertTrue(r.log.last().endsWith("camera link down (holders: b)"), r.log.last())
        b.close() // a stream ending after the link went: nothing more to release
        r.lock.releaseAll("again")
        assertEquals(1, r.platform.releases)
        assertTrue(r.lock.holders.isEmpty())
    }

    @Test
    fun aRefusedLockIsLoggedRetriedAndNeverReleased() {
        val r = Rig()
        r.platform.refuse = true
        val a = r.lock.acquire("phone live")
        assertFalse(r.lock.isHeld)
        assertEquals("W not acquired for phone live", r.log.single())
        r.platform.refuse = false
        val b = r.lock.acquire("car live")
        assertTrue(r.lock.isHeld, "the next holder tries again")
        a.close()
        b.close()
        assertEquals(1, r.platform.acquires)
        assertEquals(1, r.platform.releases)
    }

    // ---- holdingWifi: the lock follows the stream's collection ----

    private fun frames(vararg end: LiveFrame): Flow<LiveFrame> = flow {
        emit(LiveFrame.Meta("avc1", 640, 360, "h264"))
        emit(LiveFrame.Media(byteArrayOf(1), keyFrame = true))
        end.forEach { emit(it) }
        if (end.isEmpty()) awaitCancellation()
    }

    @Test
    fun heldFromTheFirstFrameUntilTheStreamEnds() = runTest {
        val r = Rig()
        val seen = mutableListOf<Boolean>()
        frames(LiveFrame.End("session_limit", "10 minutes"))
            .holdingWifi(r.lock, "phone live")
            .transformWhile { f -> seen += r.lock.isHeld; emit(f); f !is LiveFrame.End }
            .collect()
        assertEquals(listOf(true, true, true), seen)
        assertFalse(r.lock.isHeld)
        assertEquals(1 to 1, r.platform.acquires to r.platform.releases)
    }

    @Test
    fun releasedWhenTheCollectorStopsEarly() = runTest {
        val r = Rig()
        frames().holdingWifi(r.lock, "phone live").take(1).collect()
        assertFalse(r.lock.isHeld)
        assertEquals(1, r.platform.releases)
    }

    @Test
    fun releasedWhenTheStreamFails() = runTest {
        val r = Rig()
        val failing = flow {
            emit(LiveFrame.Meta("avc1", 640, 360, "h264"))
            throw IOException("link dropped")
        }
        assertFailsWith<IOException> { failing.holdingWifi(r.lock, "car live").collect() }
        assertFalse(r.lock.isHeld)
        assertEquals(1, r.platform.releases)
    }

    @Test
    fun releasedWhenCancelledAndNotTakenWithoutAFrame() = runTest {
        val r = Rig()
        val job = launch { frames().holdingWifi(r.lock, "phone live").collect() }
        runCurrent()
        assertTrue(r.lock.isHeld)
        job.cancel()
        runCurrent()
        assertFalse(r.lock.isHeld)

        // A stream that never sends a frame (refused, nothing yet) takes no lock.
        val idle = launch { flow<LiveFrame> { awaitCancellation() }.holdingWifi(r.lock, "idle").collect() }
        runCurrent()
        assertFalse(r.lock.isHeld)
        idle.cancel()
        emptyFlow<LiveFrame>().holdingWifi(r.lock, "empty").collect()
        assertEquals(1 to 1, r.platform.acquires to r.platform.releases)
    }

    @Test
    fun theRepositoryWrapperNamesTheCamera() = runTest {
        val rig = TestRig(this)
        val r = Rig()
        val repo: CameraRepository = object : CameraRepository by rig.fake {
            override fun live(camera: CameraSide): Flow<LiveFrame> = frames()
        }.holdingWifiForLive(r.lock, "car live")
        val job = launch { repo.live(CameraSide.REAR).collect() }
        runCurrent()
        assertEquals(listOf("car live rear"), r.lock.holders)
        job.cancel()
        runCurrent()
        assertFalse(r.lock.isHeld)
    }

    // ---- the real consumers, on the simulated camera ----

    private suspend fun TestScope.connected(): TestRig {
        val rig = TestRig(this)
        rig.pairDirectly()
        return rig
    }

    @Test
    fun thePhoneLiveScreenHoldsItWhileStartedAndLetsGoOnStopAndWhenCleared() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val rig = connected()
        val r = Rig()
        val store = ViewModelStore()
        val vm = ViewModelProvider.create(store, viewModelFactory { initializer { LiveViewModel(rig.manager, rig.fake.holdingWifiForLive(r.lock, "phone live")) } })[LiveViewModel::class]
        rig.manager.want(Want.UI)
        advanceTimeBy(500)
        assertFalse(r.lock.isHeld, "not started: no stream, no lock")

        vm.setForeground(true)
        advanceTimeBy(500)
        assertEquals(listOf("phone live front"), r.lock.holders)

        vm.setForeground(false) // onStop (picture-in-picture keeps the screen started)
        runCurrent()
        assertFalse(r.lock.isHeld)

        vm.setForeground(true)
        advanceTimeBy(500)
        assertTrue(r.lock.isHeld)
        store.clear() // the screen is gone (onCleared): the stream and the lock go with it
        runCurrent()
        assertFalse(r.lock.isHeld)
        assertEquals(2 to 2, r.platform.acquires to r.platform.releases)
    }

    @Test
    fun theCarViewHoldsItWhileVisibleThroughReconnectsAndLetsGoWhenClosed() = runTest {
        val rig = TestRig(this, liveSessionLimitMs = 2_000)
        rig.pairDirectly()
        rig.manager.want(Want.CAR)
        advanceTimeBy(2_000)
        val r = Rig()
        val feed = RearViewFeed(rig.manager, rig.fake.holdingWifiForLive(r.lock, "car live"), object : LiveFrameSink {
            override fun onFrame(frame: LiveFrame) = Unit
            override fun stop() = Unit
        })
        val visible = MutableStateFlow(true)
        val job = launch { feed.run(visible) }
        advanceTimeBy(1_000)
        assertEquals(listOf("car live rear"), r.lock.holders)

        advanceTimeBy(1_500) // session_limit at 2 s: a new stream, a new hold
        assertEquals(2, feed.streamsStarted)
        assertEquals(listOf("car live rear"), r.lock.holders)

        visible.value = false // the car screen hid the view
        runCurrent()
        assertFalse(r.lock.isHeld)

        visible.value = true
        advanceTimeBy(1_000)
        assertTrue(r.lock.isHeld)
        job.cancel() // the live app closed its pipe
        runCurrent()
        assertFalse(r.lock.isHeld)
        assertEquals(r.platform.acquires, r.platform.releases)
    }
}
