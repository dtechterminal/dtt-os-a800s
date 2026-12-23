package dtt.a800s.library

import dtt.a800s.ui.library.LibraryGrouping.Group
import dtt.a800s.ui.library.LibraryRows
import dtt.a800s.ui.library.LibraryRows.Place
import dtt.a800s.ui.library.LibraryRows.Visible
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** The clip at the top of the screen stays there when the list is grouped or filled differently. */
class LibraryRowsTest {
    private fun group(key: String, minutes: Iterable<Int>) = Group(key, key, "", minutes.map { clip(it) })
    private fun row(minute: Int, offset: Int) = Visible("r:" + clip(minute).id, offset)

    /** Today: header 0, rows 1..3 (0..8). Yesterday: header 4, rows 5..14 (9..38). */
    private val byDay = LibraryRows(listOf(group("d:today", 0..8), group("d:yesterday", 9..38)))

    @Test
    fun theTopmostClipStaysWhenTheTripsRegroupTheList() {
        // Trips of 4, 5, 10 and 20 clips: every one starts its own rows.
        val byTrip = LibraryRows(listOf(group("t:4", 0..3), group("t:3", 4..8), group("t:2", 9..18), group("t:1", 19..38)))
        // On screen: the row 21, 22, 23, cut off by 40 px at the top.
        val visible = listOf(row(21, -40), row(24, 200), row(27, 440))
        // t:4 is 0..2, t:3 3..5, t:2 6..10, t:1 11..18 with 21 in its first row (19, 20, 21).
        assertEquals(Place(12, 40), byTrip.place(byDay, visible))
        // A header at the top of the screen: the first clip below it counts.
        assertEquals(Place(7, -30), byTrip.place(byDay, listOf(Visible("h:d:yesterday", -10), row(9, 30), row(12, 270))))
    }

    @Test
    fun theTopmostClipStaysWhenNewClipsJoinAboveOrItIsGone() {
        val visible = listOf(row(9, -5), row(12, 235))
        val joined = LibraryRows(listOf(group("d:today", listOf(100, 101) + (0..38))))
        // 9 is the 12th clip now: the fourth row.
        assertEquals(Place(4, 5), joined.place(byDay, visible))
        val deleted = LibraryRows(listOf(group("d:today", 0..8), group("d:yesterday", 12..38)))
        assertEquals(Place(5, -235), deleted.place(byDay, visible), "the next one still there")
        assertNull(LibraryRows(listOf(group("d:older", 50..60))).place(byDay, visible))
    }

    @Test
    fun theListThatHoldsItsPlaceByItselfIsLeftAlone() {
        val visible = listOf(row(21, -40), row(24, 200))
        // Older clips joined below, three newer ones above: the same rows, also while the user scrolls.
        assertNull(LibraryRows(listOf(group("d:today", 0..8), group("d:yesterday", 9..60))).place(byDay, visible))
        assertNull(LibraryRows(listOf(group("d:today", listOf(100, 101, 102) + (0..8)), group("d:yesterday", 9..38))).place(byDay, visible))
        assertNull(byDay.place(byDay, emptyList()), "nothing was drawn yet")
    }

    @Test
    fun atTheTopTheNewestShows() {
        val top = listOf(Visible("h:d:today", 0), row(0, 60))
        assertNull(LibraryRows(listOf(group("d:today", listOf(100) + (0..38)))).place(byDay, top), "in the same group")
        assertEquals(Place(0, 0), LibraryRows(listOf(group("t:5", 100..104), group("d:today", 0..38))).place(byDay, top))
        // The note that the camera is away comes in above, and goes again.
        val offline = LibraryRows(listOf(group("d:today", 0..38)), LibraryRows.offline(listOf("a.mp4")))
        assertEquals(Place(0, 0), offline.place(byDay, top))
        assertEquals(Place(0, 0), byDay.place(offline, listOf(Visible("offline", 0), Visible("saved", 90))))
        assertNull(offline.place(byDay, listOf(row(12, -5))), "further down the row stays, by its key")
    }
}
