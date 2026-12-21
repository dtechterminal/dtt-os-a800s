package dtt.a800s.core

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.LinkBinding
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.testng.annotations.Test
import uniffi.dtt_core.DttClient
import uniffi.dtt_core.DttEventSocket
import uniffi.dtt_core.DttException
import uniffi.dtt_core.EventMessage
import uniffi.dtt_core.NoHandle
import uniffi.dtt_core.ResumeCursor
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

/**
 * Which failures of the events socket [CoreCameraRepository.events] retries on the same link
 * (app-perf-3), on stand-ins for core's objects (UniFFI's `NoHandle`): no native library needed.
 */
class CoreEventsRetryTest {

    /** What the camera does with one open of the events socket. */
    private enum class Open { REFUSED, DROPS, REVOKES, QUIET }

    private class Socket(private val how: Open, private val closed: AtomicInteger) : DttEventSocket(NoHandle) {
        private val gone = CountDownLatch(1)
        override fun nextMessage(): EventMessage {
            if (how == Open.QUIET) gone.await()
            throw DttException.Closed(if (how == Open.REVOKES) 4002u else 1006u, how.name)
        }
        override fun disconnect() = gone.countDown()
        override fun close() {
            closed.incrementAndGet()
        }
    }

    /** Answers the opens from [script] in order; the last one repeats. */
    private class Camera(private vararg val script: Open) : DttClient(NoHandle) {
        val opens = AtomicInteger()
        val closed = AtomicInteger()
        override fun openEvents(cursor: ResumeCursor?): DttEventSocket {
            val how = script[minOf(opens.getAndIncrement(), script.size - 1)]
            if (how == Open.REFUSED) throw DttException.Timeout()
            return Socket(how, closed)
        }
        override fun openEventsPerformance(cursor: ResumeCursor?): DttEventSocket = openEvents(cursor)
    }

    private fun repo(camera: Camera) = CoreCameraRepository().also {
        it.newClient = { camera }
        it.retryDelayMs = { 1 }
        it.bind(LinkBinding(0, "192.168.1.1", 80))
    }

    private suspend fun endOf(r: CoreCameraRepository, performance: Boolean = false): String =
        withTimeout(10_000) { assertFailsWith<CameraApiException> { r.events(performance).collect {} }.code }

    @Test
    fun aFailedReopenIsRetriedOnTheSameLink(): Unit = runBlocking {
        // The socket drops and the first reopen runs into the connect timeout; the Wi-Fi was fine.
        val c = Camera(Open.DROPS, Open.REFUSED, Open.REVOKES)
        assertEquals(ErrorCodes.REVOKED, endOf(repo(c)), "ended by the camera, not by the failed reopen")
        assertEquals(3, c.opens.get())
        assertEquals(2, c.closed.get(), "each opened socket is closed once")
    }

    @Test
    fun theFirstOpenOfALinkFailsDirectly(): Unit = runBlocking {
        val c = Camera(Open.REFUSED)
        assertEquals(ErrorCodes.NOT_CONNECTED, endOf(repo(c)))
        assertEquals(1, c.opens.get(), "the connection layer backs off, not this flow")
    }

    @Test
    fun theReopenForPerformanceIsRetriedToo(): Unit = runBlocking {
        // ConnectionManager collects a new flow on the same link when the Performance hold changes.
        val c = Camera(Open.QUIET, Open.REFUSED, Open.REVOKES)
        val r = repo(c)
        withTimeoutOrNull(300) { r.events().collect {} }
        assertEquals(1, c.closed.get())
        assertEquals(ErrorCodes.REVOKED, endOf(r, performance = true))
        assertEquals(3, c.opens.get())
        // A new link starts over: its first open fails directly.
        val d = Camera(Open.REFUSED)
        r.newClient = { d }
        r.bind(LinkBinding(0, "192.168.1.1", 80))
        assertEquals(ErrorCodes.NOT_CONNECTED, endOf(r))
        assertEquals(1, d.opens.get())
    }

    @Test
    fun aCameraThatStaysAwayEndsTheStreamAfterFiveRetries(): Unit = runBlocking {
        val c = Camera(Open.DROPS, Open.REFUSED)
        assertEquals(ErrorCodes.NOT_CONNECTED, endOf(repo(c)))
        assertEquals(6, c.opens.get(), "the socket that dropped and five failed reopens")
    }
}
