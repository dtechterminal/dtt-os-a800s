package dtt.a800s.i18n

import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.test.assertEquals

@Test(singleThreaded = true)
class TrTest {
    @AfterMethod
    fun english() = I18n.set("en", emptyMap())

    @Test
    fun englishIsTheKey() {
        assertEquals("Format card", tr("Format card"))
        assertEquals("3 of 7 clips", tr("{0} of {1} clips", 3, 7))
        assertEquals("1 clip", trn(1, "{0} clip", "{0} clips"))
        assertEquals("0 clips on Card", trn(0, "{0} clip on {1}", "{0} clips on {1}", "Card"))
        assertEquals("{x} {9} {", tr("{x} {9} {", 1))
    }

    @Test
    fun russianHasThreeForms() {
        I18n.set("ru", mapOf("{0} clip||{0} clips" to "{0} ролик||{0} ролика||{0} роликов", "{0} of {1}" to "из {1}: {0}"))
        val forms = listOf(1, 2, 5, 11, 12, 21, 24, 111).map { trn(it, "{0} clip", "{0} clips").substringAfter(' ') }
        assertEquals(listOf("ролик", "ролика", "роликов", "роликов", "роликов", "ролик", "ролика", "роликов"), forms)
        assertEquals("из 7: 3", tr("{0} of {1}", 3, 7))
        assertEquals("No translation", tr("No translation"))
    }

    @Test
    fun aNoteTellsSameWordsApartAndIsNeverShown() {
        assertEquals("Drive", tr("Drive##drivetrain"))
        assertEquals("Normal", trOf(trKey("Normal##clips")))
        I18n.set("ru", mapOf("Drive" to "Поездка", "Drive##drivetrain" to "Привод"))
        assertEquals(listOf("Поездка", "Привод", "Normal"), listOf(tr("Drive"), tr("Drive##drivetrain"), tr("Normal##clips")))
    }

    @Test
    fun aTagFindsItsLanguage() {
        assertEquals(listOf("pt", "ru", "en", "fa"), listOf("pt-PT", "ru", "de-DE", "fa_IR").map(I18n::match))
    }

    @Test
    fun thePhonesFirstKnownLanguageIsTaken() {
        assertEquals("hi", I18n.firstOf(listOf("ta-IN", "hi-IN", "en-IN")))
        assertEquals("en", I18n.firstOf(listOf("de-DE")))
        assertEquals("en", I18n.firstOf(emptyList()))
    }

    @Test
    fun datesAndNumbersFollowTheTexts() {
        fun of(lang: String, vararg phone: String) = I18n.localeFor(lang, phone.map(Locale::forLanguageTag))
        // The phone's own locale for the language, also when another one is first.
        assertEquals("en-GB", of("en", "en-GB").toLanguageTag())
        assertEquals("hi-IN", of("hi", "hi", "en-US", "hi-IN").toLanguageTag())
        // A language the phone doesn't speak, in the phone's region; no region known.
        assertEquals("ru-IN", of("ru", "en-IN").toLanguageTag())
        assertEquals("es", of("es", "en").toLanguageTag())
        // Persian words with the digits the camera and the clip names use.
        val day = LocalDate.of(2026, 12, 3).format(DateTimeFormatter.ofPattern("d MMM", of("fa", "fa-IR")))
        assertEquals("3 دسامبر", day)
        assertEquals("1.5", String.format(of("fa", "fa-IR"), "%.1f", 1.5).replace('\u066B', '.'))
    }

    @Test
    fun theCamerasWordsAreLookedUp() {
        I18n.set("es", mapOf("no SD card" to "no hay tarjeta SD"))
        assertEquals("storage: no hay tarjeta SD", trError("storage: no SD card"))
        assertEquals("no hay tarjeta SD", trError("no SD card"))
        assertEquals("sd_error: something new", trError("sd_error: something new"))
        assertEquals("Kept", trOf(trKey("Kept")))
    }
}
