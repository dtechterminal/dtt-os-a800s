package dtt.a800s.core

import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.LinkBinding
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.testng.annotations.Test
import uniffi.dtt_core.Camera
import uniffi.dtt_core.DttClient
import uniffi.dtt_core.DttEventSocket
import uniffi.dtt_core.DttLiveStream
import uniffi.dtt_core.GpsLogInfo
import uniffi.dtt_core.LiveMessage
import uniffi.dtt_core.NoHandle
import uniffi.dtt_core.ResumeCursor
import uniffi.dtt_core.Still
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * What a cancelled caller of [CoreCameraRepository] waits for while core blocks on a stalled link
 * (app-perf-4), on stand-ins for core's objects (UniFFI's `NoHandle`): no native library needed.
 */
class CoreCancelTest {

    /** Every call blocks until [answer]. */
    private class Stalled : DttClient(NoHandle) {
        val answer = CountDownLatch(1)
        val calls = AtomicInteger()
        val opened = AtomicInteger()
        val disconnected = AtomicInteger()
        val closed = AtomicInteger()

        private fun <T> blocked(result: () -> T): T {
            calls.incrementAndGet()
            answer.await(20, TimeUnit.SECONDS)
            return result()
        }

        override fun still(camera: Camera, large: Boolean, ifNoneMatch: String?): Still? = blocked { null }
        override fun gpsLogs(): List<GpsLogInfo> = blocked { emptyList() }
        override fun openLive(camera: Camera): DttLiveStream = blocked { opened.incrementAndGet(); Live() }
        override fun openEvents(cursor: ResumeCursor?): DttEventSocket = blocked { opened.incrementAndGet(); Events() }

        inner class Live : DttLiveStream(NoHandle) {
            override fun nextMessage(): LiveMessage? = null
            override fun disconnect() { disconnected.incrementAndGet() }
            override fun close() { closed.incrementAndGet() }
        }

        inner class Events : DttEventSocket(NoHandle) {
            override fun disconnect() { disconnected.incrementAndGet() }
            override fun close() { closed.incrementAndGet() }
        }
    }

    private fun repo(client: DttClient) = CoreCameraRepository().also { it.newClient = { client }; bind(it) }

    private fun bind(r: CoreCameraRepository) = r.bind(LinkBinding(0, "192.168.1.1", 80))

    private suspend fun until(what: String, ok: () -> Boolean) =
        withTimeoutOrNull(5_000) { while (!ok()) delay(10); true } ?: error("never: $what")

    private inline fun tookMs(block: () -> Unit): Long {
        val t0 = System.nanoTime()
        block()
        return (System.nanoTime() - t0) / 1_000_000
    }

    @Test
    fun aTimeoutAroundABlockedStillReturnsOnTime(): Unit = runBlocking {
        val c = Stalled()
        val r = repo(c)
        val took = tookMs { assertNull(withTimeoutOrNull(300) { r.still(CameraSide.REAR) }) }
        assertTrue(took < 1_500, "waited $took ms for a 300 ms timeout")
        c.answer.countDown()
    }

    @Test
    fun aLiveStreamThatOpensAfterItsCallerLeftIsClosed(): Unit = runBlocking {
        // A quick camera switch in the car: the old open answers when nobody waits for it any more.
        val c = Stalled()
        val r = repo(c)
        val viewer = launch(Dispatchers.Default) { r.live(CameraSide.REAR).collect {} }
        until("asked") { c.calls.get() == 1 }
        val took = tookMs { viewer.cancel(); viewer.join() }
        assertTrue(took < 1_500, "the switch waited $took ms for the open")
        assertEquals(0, c.opened.get())
        c.answer.countDown()
        until("closed") { c.closed.get() == 1 }
        assertEquals(1, c.opened.get())
        assertEquals(1, c.disconnected.get(), "the camera's viewer slot is given back")
    }

    @Test
    fun anEventsSocketThatOpensAfterItsCallerLeftIsClosed(): Unit = runBlocking {
        val c = Stalled()
        val r = repo(c)
        val session = launch(Dispatchers.Default) { r.events().collect {} }
        until("asked") { c.calls.get() == 1 }
        session.cancel()
        withTimeout(1_500) { session.join() }
        c.answer.countDown()
        until("closed") { c.closed.get() == 1 && c.disconnected.get() == 1 }
    }

    @Test
    fun aNewLiveStreamIsNotAskedForWhileALeftOneIsStillOpening(): Unit = runBlocking {
        // camweb is slow and the car's stall rule tries again and again: the old requests must not
        // be served first and take the viewer slots.
        val c = Stalled()
        val r = repo(c)
        val took = tookMs { repeat(10) { withTimeoutOrNull(50) { r.live(CameraSide.REAR).collect {} } } }
        assertTrue(took < 3_000, "waiting can be cancelled: $took ms")
        assertEquals(1, c.calls.get(), "one request at the camera")
        val viewer = launch(Dispatchers.Default) { r.live(CameraSide.FRONT).collect {} }
        // Stills and the events socket have their own places.
        withTimeoutOrNull(50) { r.still(CameraSide.REAR) }
        val events = launch(Dispatchers.Default) { r.events().collect {} }
        until("asked for the others") { c.calls.get() == 3 }
        assertEquals(0, c.opened.get())
        c.answer.countDown()
        withTimeout(2_000) { viewer.join() }
        assertEquals(4, c.calls.get(), "the stream that is wanted now")
        until("both closed") { c.closed.get() >= 2 }
        events.cancel()
    }

    @Test
    fun aNewLinkDoesNotWaitForTheOldLinksStream(): Unit = runBlocking {
        val c = Stalled()
        val r = repo(c)
        withTimeoutOrNull(50) { r.live(CameraSide.REAR).collect {} }
        val waiting = launch(Dispatchers.Default, CoroutineStart.UNDISPATCHED) { r.live(CameraSide.REAR).collect {} }
        val next = Stalled().also { it.answer.countDown() }
        r.newClient = { next }
        bind(r)
        withTimeout(2_000) { waiting.join(); r.live(CameraSide.FRONT).collect {} }
        assertEquals(2, next.closed.get())
        assertEquals(1, c.calls.get())
        c.answer.countDown()
    }

    @Test
    fun abandonedCallsAreBoundedAndANewLinkStartsClean(): Unit = runBlocking {
        val c = Stalled()
        val r = repo(c)
        repeat(8) { assertNull(withTimeoutOrNull(50) { r.still(CameraSide.REAR) }) }
        assertEquals(4, c.calls.get(), "four threads at most wait on the stalled link")
        // The one waiting for a place goes on with the next link, whose camera answers.
        val waiting = async(Dispatchers.Default, CoroutineStart.UNDISPATCHED) { r.still(CameraSide.REAR) }
        val next = Stalled().also { it.answer.countDown() }
        r.newClient = { next }
        bind(r)
        withTimeout(2_000) { waiting.await(); r.still(CameraSide.FRONT) }
        assertEquals(2, next.calls.get())
        c.answer.countDown()
    }

    @Test
    fun aCallThatWasLeftGivesItsPlaceBackWhenItEnds(): Unit = runBlocking {
        val c = Stalled()
        val r = repo(c)
        repeat(4) { withTimeoutOrNull(50) { r.still(CameraSide.REAR) } }
        c.answer.countDown()
        withTimeout(2_000) { repeat(6) { r.gpsLogs() } }
        assertEquals(10, c.calls.get())
    }
}
