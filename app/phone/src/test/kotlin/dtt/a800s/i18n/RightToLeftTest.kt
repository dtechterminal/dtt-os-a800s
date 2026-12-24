package dtt.a800s.i18n

import dtt.a800s.ui.common.Format
import dtt.a800s.ui.common.hasRightToLeft
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class RightToLeftTest {
    @Test
    fun onlyLettersDecide() {
        assertTrue(hasRightToLeft("A800S متصل است"))
        listOf("", "12:30 – 12:45", "482 913", "DTT-A800S-1F2E").forEach { assertFalse(hasRightToLeft(it), it) }
    }

    @Test
    fun aWaysArrowPointsToWhereItEnds() {
        assertEquals("Office → Home", Format.way("Office", "Home"))
        assertEquals("خانه ← Office", Format.way("خانه", "Office"))
    }
}
