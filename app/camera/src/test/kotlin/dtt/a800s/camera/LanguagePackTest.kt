package dtt.a800s.camera

import dtt.a800s.camera.logic.LanguagePack
import dtt.a800s.i18n.I18n
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

class LanguagePackTest {
    /** The repository's own packs, which the app carries. */
    private fun pack(code: String) = File("../../shell/packs/$code.dttlang").readBytes()

    @Test
    fun everyLanguageOfTheAppHasItsPack() {
        val refs = I18n.LANGUAGES.map { it.first }.filter { it != "en" }.map { code ->
            assertNotNull(LanguagePack.read(pack(code)), code).also { assertEquals(code, it.language) }
        }
        assertEquals(1, refs.map { it.styles }.toSet().size, "all made for the same firmware")
        assertEquals(refs.size, refs.map { it.id }.toSet().size)
    }

    @Test
    fun aDamagedFileIsNoPack() {
        val good = pack("es")
        for (at in listOf(0, 9, 13, 28, 40, good.size - 1)) {
            assertNull(LanguagePack.read(good.copyOf().also { it[at] = (it[at] + 1).toByte() }), "byte $at")
        }
        assertNull(LanguagePack.read(good.copyOf(good.size - 1)))
        assertNull(LanguagePack.read(good.copyOf(32)))
        assertNull(LanguagePack.read(ByteArray(0)))
    }
}
