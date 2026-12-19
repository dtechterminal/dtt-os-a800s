package dtt.a800s

import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.logic.Trips
import dtt.a800s.ui.home.HomeViewModel
import dtt.a800s.ui.library.LibraryFilter
import dtt.a800s.ui.library.LibraryGrouping
import org.testng.annotations.Test
import java.time.LocalDate
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class LogicTest {
    @Test
    fun versionComparison() {
        assertTrue(HomeViewModel.newer("0.3.0", "0.2.4"))
        assertTrue(HomeViewModel.newer("1.10", "1.9"))
        assertFalse(HomeViewModel.newer("0.2.4", "0.2.4"))
        assertFalse(HomeViewModel.newer("0.2", "0.2.1"))
    }

    @Test
    fun libraryFilterFromHomeCards() {
        assertEquals(LibraryFilter.EVENTS, LibraryFilter.of(ClipCategory.PARKING))
        assertEquals(LibraryFilter.ALL, LibraryFilter.of(null))
    }

    private fun clip(id: String, at: LocalDateTime, cat: ClipCategory = ClipCategory.NORMAL) =
        Clip(id, cat, "NO", at, 1, 60.0, false, null, false, emptyList())

    @Test
    fun clipsGroupByDriveElseByDay() {
        val zone = ZONE
        val start = LocalDateTime.of(2026, 12, 17, 18, 0)
        val trip = Trips.Trip(start.atZone(zone).toInstant(), start.plusMinutes(40).atZone(zone).toInstant(), 18_000.0, "Office", "Home", 0, emptyList())
        val clips = listOf(
            clip("a", start.plusMinutes(10)),
            clip("b", start.plusMinutes(1)),
            clip("c", start.minusHours(5), ClipCategory.PARKING),
        )
        val g = LibraryGrouping.group(clips, listOf(trip), zone, LocalDate.of(2026, 12, 17))
        assertEquals(2, g.size)
        assertEquals("Today · Office → Home", g[0].title)
        assertEquals("18.0 km · 40 min", g[0].meta)
        assertEquals(listOf("a", "b"), g[0].clips.map { it.id })
        assertEquals("Today · Parked", g[1].title)
        assertEquals("1 event", g[1].meta)
    }
}
