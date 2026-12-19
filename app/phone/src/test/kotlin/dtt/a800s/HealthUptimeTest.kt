package dtt.a800s

import dtt.a800s.ui.health.HealthUptime
import org.testng.annotations.Test
import kotlin.test.assertEquals

/** Health's "Up" counts on from the last `device` report (API §5.1 sends it only on change). */
class HealthUptimeTest {
    @Test
    fun countsOnWhileConnected() {
        // 1 h 32 min reported, 8 min 20 s later: 1 h 40 min.
        assertEquals(5_520L + 500L, HealthUptime.now(5_520, receivedMs = 10_000, nowMs = 510_000, connected = true))
    }

    @Test
    fun staysTheLastReportOffline() {
        assertEquals(5_520L, HealthUptime.now(5_520, receivedMs = 10_000, nowMs = 510_000, connected = false))
    }

    @Test
    fun neverGoesBack() {
        assertEquals(5_520L, HealthUptime.now(5_520, receivedMs = 10_000, nowMs = 9_000, connected = true))
    }
}
