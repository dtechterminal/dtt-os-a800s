package dtt.a800s.i18n

import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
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
    fun aTagFindsItsLanguage() {
        assertEquals(listOf("pt", "ru", "en", "fa"), listOf("pt-PT", "ru", "de-DE", "fa_IR").map(I18n::match))
    }
}
