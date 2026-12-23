package dtt.a800s.camera

import dtt.a800s.camera.logic.CardSpace
import dtt.a800s.camera.logic.CardSpace.Kind
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class CardSpaceTest {
    private val gb = 1_000_000_000L
    private val files = listOf(
        FilesSummary(ClipCategory.EVENT, CameraSide.FRONT, 10, 3 * gb, gb / 2),
        FilesSummary(ClipCategory.EVENT, CameraSide.REAR, 9, gb, gb / 2),
        FilesSummary(ClipCategory.NORMAL, CameraSide.FRONT, 100, 40 * gb),
    )
    private val none = mapOf("card_event_percent" to "0", "card_event_full" to "keep", "card_parking_percent" to "0", "card_parking_full" to "overwrite")

    @Test
    fun usedAndFree() {
        assertEquals(CardSpace.Use(10, 5 * gb, null), CardSpace.use(ClipCategory.EVENT, files, 100 * gb, none))
        val u = CardSpace.use(ClipCategory.EVENT, files, 100 * gb, none + ("card_event_percent" to "20"))
        assertEquals(20 * gb to 15 * gb, u.shareBytes to u.freeBytes)
        assertEquals(0, CardSpace.use(ClipCategory.EVENT, files, 10 * gb, none + ("card_event_percent" to "20")).freeBytes)
    }

    @Test
    fun whatTheCameraWouldRefuse() {
        assertTrue(CardSpace.allowed("card_event_percent", "50", none + ("card_parking_percent" to "30")))
        assertFalse(CardSpace.allowed("card_event_percent", "50", none + ("card_parking_percent" to "40")))
        assertFalse(CardSpace.allowed("card_parking_full", "keep", none + ("card_parking_percent" to "10")))
        val both = none + mapOf("card_event_percent" to "10", "card_parking_percent" to "10", "card_parking_full" to "keep")
        assertFalse(CardSpace.allowed("card_event_percent", "0", both))
    }

    @Test
    fun saysWhenClipsGo() {
        fun deletes(id: String, v: String, now: Map<String, String> = none) = CardSpace.deletes(Kind.EVENT, id, v, now, files, 100 * gb)
        assertFalse(deletes("card_event_percent", "5"), "5 GB are used of 5 GB, and the old ones are kept")
        assertFalse(deletes("card_event_full", "overwrite", none + ("card_event_percent" to "10")))
        val small = CardSpace.deletes(Kind.EVENT, "card_event_full", "overwrite", none + ("card_event_percent" to "5"), files, 60 * gb)
        assertTrue(small)
    }
}
