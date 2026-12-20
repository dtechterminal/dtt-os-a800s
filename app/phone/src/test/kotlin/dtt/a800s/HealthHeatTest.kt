package dtt.a800s

import dtt.a800s.camera.Thermal
import dtt.a800s.connection.TempSample
import dtt.a800s.ui.health.HealthHeat
import org.testng.annotations.Test
import java.time.Instant
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A51: Health's headline names its sensor, and the 85° line is only the battery's. */
class HealthHeatTest {
    private fun thermal(soc: Double?, battery: Double?) = Thermal(null, null, soc, battery, emptySet())

    @Test
    fun aSwitchBootWithoutABatteryReadingSaysChip() {
        // Run 3's recorderd boot: chip 90°, no battery_c. The old headline read "Heat now 90°".
        val h = HealthHeat.headline(thermal(90.0, null))
        assertEquals("Chip now", h.label)
        assertEquals(90.0, h.valueC)
        assertEquals("No battery reading from the camera", h.detail)
    }

    @Test
    fun theBatteryLeadsWhenTheCameraReportsIt() {
        val h = HealthHeat.headline(thermal(90.0, 52.0))
        assertEquals("Battery now", h.label)
        assertEquals(52.0, h.valueC)
        assertEquals("chip 90°", h.detail)
        val none = HealthHeat.headline(null)
        assertEquals("Heat now", none.label)
        assertNull(none.valueC)
    }

    @Test
    fun theShutdownLineNeedsBatteryReadings() {
        val t0 = Instant.parse("2026-12-20T02:40:00Z")
        val chipOnly = (0L..5).map { TempSample(t0.plusSeconds(it * 10), 88.0 + it % 3, null) }
        assertFalse(HealthHeat.showsShutdownLine(chipOnly), "no battery reading to compare 85° with")
        assertTrue(HealthHeat.showsShutdownLine(chipOnly + TempSample(t0.plusSeconds(60), 90.0, 52.0)))
        assertFalse(HealthHeat.showsShutdownLine(emptyList()))
    }
}
