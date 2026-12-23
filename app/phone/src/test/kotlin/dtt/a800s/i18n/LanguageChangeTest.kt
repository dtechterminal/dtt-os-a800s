package dtt.a800s.i18n

import dtt.a800s.camera.CameraSide
import dtt.a800s.car.CarAlertPolicy
import dtt.a800s.car.CarModel
import dtt.a800s.car.RearViewFeed
import dtt.a800s.car.RearViewPolicy
import dtt.a800s.car.RearViewStatus
import dtt.a800s.connection.LinkStatus
import dtt.a800s.connection.OfflineNote
import dtt.a800s.connection.WifiOffWords
import dtt.a800s.diag.ExitReasons
import dtt.a800s.media.RearMedia
import dtt.a800s.ui.perf.HistoryFilter
import dtt.a800s.ui.perf.Vehicle
import dtt.a800s.ui.settings.SettingsPage
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals

/** Texts kept in objects and enums follow the language when it changes while the app runs. */
class LanguageChangeTest {
    @AfterTest fun english() = I18n.set("en", emptyMap())

    private val samples: Map<String, () -> String> = mapOf(
        "Speed cameras" to { SettingsPage.SPEEDCAMS.title },
        "Try again" to { OfflineNote.Action.RECONNECT.label },
        "Wi-Fi is off" to { WifiOffWords.SHORT },
        "No rec" to { LinkStatus.CHIP_NOT_REC },
        "Waiting for the camera…" to { RearViewPolicy.WAITING },
        "Camera not connected" to { CarModel.NOT_CONNECTED },
        "Camera disconnected" to { CarAlertPolicy.DISCONNECTED.title },
        "Square fill" to { RearMedia.Picture.SQUARE.label },
        "Storage" to { RearMedia.StatusLine.STORAGE.title },
        "Braking" to { HistoryFilter.BRAKING.label },
        "Twin turbo" to { Vehicle.INTAKES.getValue("twin_turbo") },
        "Crashed" to { ExitReasons.label(4, null, 0) },
        "Rear camera · live" to { RearViewFeed.describe(RearViewStatus(CameraSide.REAR, live = true)) },
        "Clip length" to { cameraText("Clip length") },
        "Hot" to { heatWord("hot") },
    )

    @Test fun `the same places give the new language after a change, and English again`() {
        repeat(2) {
            I18n.set("es", samples.keys.associateWith { "es:$it" })
            samples.forEach { (key, text) -> assertEquals("es:$key", text()) }
            I18n.set("en", emptyMap())
            samples.forEach { (key, text) -> assertEquals(key, text()) }
        }
    }

    @Test fun `words of newer camera software stay as the camera sent them`() {
        I18n.set("es", mapOf("Clip length" to "Duración"))
        assertEquals("Duración", cameraText("Clip length"))
        assertEquals("Some new setting", cameraText("Some new setting"))
        assertEquals("Blazing", heatWord("blazing"))
    }
}
