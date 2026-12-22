package dtt.a800s.library

import dtt.a800s.ZONE
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.logic.GpsLines
import dtt.a800s.camera.logic.Trips
import dtt.a800s.ui.library.Timeline
import org.testng.annotations.Test
import java.time.LocalDate
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Clips on Library's time axis: newest at the top, breaks as one row, the moment under the line. */
class TimelineTest {
    private val noon = LocalDateTime.of(2026, 12, 17, 12, 0)

    private fun rows(vararg clips: Clip, trips: List<Trips.Trip> = emptyList()) = Timeline.rows(clips.toList(), trips, ZONE)
    private fun kinds(rows: List<Timeline.Row>) = rows.joinToString(" ") { it::class.simpleName!! }
    private fun video(at: LocalDateTime, seconds: Double? = 60.0) = clip(0, seconds).copy(id = "v$at", localTime = at)
    private fun photo(at: LocalDateTime) = clip(0, null).copy(id = "p$at", localTime = at, category = ClipCategory.PHOTO)

    @Test
    fun clipsInARowAreOneRunNewestFirst() {
        val rows = rows(clip(2), clip(0), clip(1))
        assertEquals("Day Run Piece Piece Piece", kinds(rows))
        assertEquals(listOf(clip(0).id, clip(1).id, clip(2).id), rows.filterIsInstance<Timeline.Piece>().map { it.clip.id })
        val run = rows[1] as Timeline.Run
        assertEquals(noon.minusMinutes(2) to noon.plusMinutes(1), run.from to run.to)
    }

    @Test
    fun aBreakIsOneRowThatSaysHowLong() {
        // A second between the names is how clips follow each other; two minutes are a break.
        val rows = rows(video(noon), video(noon.minusSeconds(61)), video(noon.minusSeconds(61 + 60 + 120)))
        assertEquals("Day Run Piece Piece Gap Run Piece", kinds(rows))
        assertEquals(120, (rows[4] as Timeline.Gap).seconds)
        assertTrue(rows[4].heightDp < 60, "as short for a night as for a minute")
    }

    @Test
    fun aNewDayHasItsHeadingAndNoGap() {
        val yesterday = noon.minusDays(1)
        val rows = rows(video(noon), video(yesterday))
        assertEquals("Day Run Piece Day Run Piece", kinds(rows))
        assertEquals(listOf(noon.toLocalDate() to 0, yesterday.toLocalDate() to 3), Timeline.days(rows))
    }

    @Test
    fun aRecordingOverMidnightIsCutThere() {
        val midnight = LocalDate.of(2026, 12, 17).atStartOfDay()
        assertEquals("Day Run Piece Day Run Piece", kinds(rows(video(midnight.plusSeconds(30)), video(midnight.minusSeconds(30)))))
    }

    @Test
    fun aPhotoNeitherBreaksNorShortensTheClipItWasTakenIn() {
        val rows = rows(video(noon.plusSeconds(60)), photo(noon.plusSeconds(20)), video(noon))
        assertEquals("Day Run Piece Piece Piece", kinds(rows))
        assertEquals(listOf(60.0, 0.0, 60.0), rows.filterIsInstance<Timeline.Piece>().map { it.seconds })
    }

    @Test
    fun aClipOfUnknownLengthReachesToTheNextButNoFurtherThanAMinute() {
        val pieces = rows(video(noon, null), video(noon.minusSeconds(25), null), video(noon.minusHours(1), null)).filterIsInstance<Timeline.Piece>()
        assertEquals(listOf(60.0, 25.0, 60.0), pieces.map { it.seconds })
    }

    @Test
    fun aClipStillRecordedReachesToTheListingAndNotIntoTheFuture() {
        val now = clip(0, null, growing = true)
        fun seconds(listed: LocalDateTime) = Timeline.rows(listOf(now), emptyList(), ZONE, listed).filterIsInstance<Timeline.Piece>().single().seconds
        assertEquals(20.0, seconds(noon.plusSeconds(20)))
        assertEquals(60.0, seconds(noon.plusHours(1)), "a list from long ago")
        assertEquals(1.0, seconds(noon.minusHours(1)), "clocks that disagree")
    }

    @Test
    fun aDamagedLengthDoesNotFillTheList() {
        val rows = rows(video(noon, 1e9), video(noon.minusMinutes(1), Double.NaN), video(noon.minusMinutes(2), -5.0))
        assertTrue(rows.all { it.heightDp in 1f..1_200f })
        assertEquals(listOf(60.0, 60.0), rows.filterIsInstance<Timeline.Piece>().drop(1).map { it.seconds })
    }

    @Test
    fun anEventHasRoomForItsCard() {
        val event = clip(0, 10.0).copy(category = ClipCategory.EVENT)
        assertEquals(Timeline.CARD_DP, rows(event).filterIsInstance<Timeline.Piece>().single().heightDp)
    }

    @Test
    fun theRunNamesItsTrip() {
        val at = noon.atZone(ZONE).toInstant()
        val trip = Trips.Trip(at.minusSeconds(300), at.plusSeconds(300), 1_000.0, "Home", "Office", null, emptyList<GpsLines.Line.Point>())
        val runs = rows(video(noon), video(noon.minusHours(3)), trips = listOf(trip)).filterIsInstance<Timeline.Run>()
        assertEquals(listOf(trip, null), runs.map { it.trip })
    }

    @Test
    fun theLineReadsTheSecondOfTheClip() {
        val rows = rows(video(noon), video(noon.minusHours(1)))
        // Day, Run, Piece, Gap, Run, Piece. A clip's top is its end.
        assertEquals(noon.plusSeconds(60), Timeline.at(rows, 2, 0f)!!.time)
        assertEquals(noon.plusSeconds(15), Timeline.at(rows, 2, 0.75f)!!.time)
        assertEquals(noon.plusSeconds(60), Timeline.at(rows, 0, 0.5f)!!.time, "on a heading: the clip below, from its end")
        assertEquals(noon.minusHours(1).plusSeconds(60), Timeline.at(rows, 3, 0.5f)!!.time, "in a gap: the older clip")
        assertEquals(noon.minusHours(1), Timeline.at(rows, 99, 0f)!!.time, "past the end: the oldest clip's start")
        assertNull(Timeline.at(emptyList(), 0, 0f))
    }

    @Test
    fun everyFiveMinutesAreWrittenBesideTheClips() {
        val piece = rows(video(noon.minusMinutes(1).minusSeconds(30), 120.0)).filterIsInstance<Timeline.Piece>().single()
        val (time, y) = assertNotNull(piece.ticks.singleOrNull())
        assertEquals(noon, time)
        assertEquals(0.25f, y, 0.001f)
        assertEquals(listOf(noon), rows(video(noon)).filterIsInstance<Timeline.Piece>().single().ticks.map { it.first }, "at a clip's start")
        assertTrue(rows(video(noon.minusMinutes(1))).filterIsInstance<Timeline.Piece>().single().ticks.isEmpty(), "noon is the next clip's")
    }

    @Test
    fun noTwoRowsShareAKey() {
        val rows = rows(*(0 until 300).map { clip(it * 7) }.toTypedArray(), photo(noon.minusMinutes(3)))
        assertEquals(rows.size, rows.map { it.key }.toSet().size)
    }
}
