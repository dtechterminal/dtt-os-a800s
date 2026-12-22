package dtt.a800s.ui.library

import dtt.a800s.camera.Clip
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.logic.Trips
import java.time.Duration
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId

/**
 * Library's timeline: the clips on one time axis, newest at the top, so going down goes back in
 * time. A clip is as tall as it is long, but leaves room for its picture; the time without a recording is one short row that says how long it was.
 *
 * Times are the camera's local times, as in the clips' names.
 */
object Timeline {
    /** One item of the list, [heightDp] tall. */
    sealed interface Row {
        val key: String
        val heightDp: Float
    }

    data class Day(val date: LocalDate) : Row {
        override val key get() = "d:$date"
        override val heightDp get() = 44f
    }

    /** Stands above the clips recorded without a break from [from] to [to]. */
    data class Run(override val key: String, val from: LocalDateTime, val to: LocalDateTime, val trip: Trips.Trip?) : Row {
        override val heightDp get() = 40f
    }

    /** A clip, or a photo ([seconds] 0). Its top is its end, its bottom its start. */
    data class Piece(val clip: Clip, val seconds: Double, override val heightDp: Float) : Row {
        override val key get() = "c:" + clip.id
        val start: LocalDateTime get() = clip.localTime
        val end: LocalDateTime get() = start.plusNanos((seconds * 1e9).toLong())
        val event: Boolean get() = isEvent(clip)

        /** The times to write beside the clip, each with its place from the top (0–1). */
        val ticks: List<Pair<LocalDateTime, Float>> get() {
            if (seconds <= 0) return emptyList()
            val end = end
            var t = start.withSecond(0).withNano(0).withMinute(start.minute / TICK_MIN * TICK_MIN)
            if (t.isBefore(start)) t = t.plusMinutes(TICK_MIN.toLong())
            return generateSequence(t) { it.plusMinutes(TICK_MIN.toLong()) }.takeWhile { it.isBefore(end) }
                .map { it to (Duration.between(it, end).toMillis() / 1000.0 / seconds).toFloat() }.toList()
        }
    }

    /** Nothing of the list for [seconds]. */
    data class Gap(override val key: String, val seconds: Long) : Row {
        override val heightDp get() = 36f
    }

    /** What is under the line: the clip and the second of it. */
    data class Moment(val piece: Piece, val atS: Double) {
        val time: LocalDateTime get() = piece.start.plusNanos((atS * 1e9).toLong())
    }

    /** [listed]: when the list was made; a clip still being recorded then reaches no further. */
    fun rows(clips: List<Clip>, trips: List<Trips.Trip>, zone: ZoneId, listed: LocalDateTime? = null): List<Row> {
        val finder = LibraryGrouping.TripFinder(trips, zone)
        val out = mutableListOf<Row>()
        val run = mutableListOf<Piece>()
        fun close() {
            if (run.isEmpty()) return
            val from = run.minOf { it.start }
            out += Run("r:" + run.last().clip.id, from, run.maxOf { it.end }, run.firstNotNullOfOrNull { finder.of(it.start) })
            out += run
            run.clear()
        }
        var above: LocalDateTime? = null
        val pieces = clips.sortedWith(compareByDescending<Clip> { it.localTime }.thenByDescending { it.index }).map { c ->
            piece(c, above ?: listed?.takeIf { c.files.any { f -> f.growing } }).also { if (it.seconds > 0) above = c.localTime }
        }
        // How far each item and everything older reaches: a photo is taken while an older clip still records.
        val reach = pieces.map { it.end }.toTypedArray()
        for (i in reach.size - 2 downTo 0) reach[i] = maxOf(reach[i], reach[i + 1])
        pieces.forEachIndexed { i, piece ->
            val newer = pieces.getOrNull(i - 1)?.start
            val day = piece.start.toLocalDate()
            val gap = if (newer == null) 0 else Duration.between(reach[i], newer).seconds
            if (newer?.toLocalDate() != day) {
                close()
                out += Day(day)
            } else if (gap > BREAK_S) {
                close()
                out += Gap("g:" + piece.clip.id, gap)
            }
            run += piece
        }
        close()
        return out
    }

    /** [above]: the start of the next newer video, or what else the clip cannot reach past. */
    private fun piece(c: Clip, above: LocalDateTime?): Piece {
        val seconds = if (c.category == ClipCategory.PHOTO) 0.0 else {
            val known = c.durationS?.takeIf { it.isFinite() && it > 0 } ?: CLIP_S
            // Names have whole seconds: a clip never reaches into the next.
            val room = above?.let { Duration.between(c.localTime, it).toMillis() / 1000.0 } ?: known
            minOf(known, room).coerceAtLeast(1.0)
        }
        val least = if (seconds == 0.0 || isEvent(c)) CARD_DP else PICTURE_DP
        return Piece(c, seconds, (seconds / 60 * DP_PER_MIN).toFloat().coerceIn(least, MOST_DP))
    }

    private fun isEvent(c: Clip) = c.category == ClipCategory.EVENT || c.category == ClipCategory.PARKING

    /**
     * What a line [offset] (0–1) down item [item] points at. On a heading or a gap it is the end of
     * the next clip below, else the start of the one above. Null: there is no clip.
     */
    fun at(rows: List<Row>, item: Int, offset: Float): Moment? {
        (rows.getOrNull(item) as? Piece)?.let { return Moment(it, it.seconds * (1 - offset.coerceIn(0f, 1f))) }
        for (i in item.coerceAtLeast(0) until rows.size) (rows[i] as? Piece)?.let { return Moment(it, it.seconds) }
        for (i in minOf(item, rows.size) - 1 downTo 0) (rows[i] as? Piece)?.let { return Moment(it, 0.0) }
        return null
    }

    /** The days in the list, newest first, with the item each starts at. */
    fun days(rows: List<Row>): List<Pair<LocalDate, Int>> = rows.mapIndexedNotNull { i, r -> (r as? Day)?.let { it.date to i } }

    /** A clip of a minute is as tall as its picture: the pictures of a run make a film strip. */
    const val DP_PER_MIN = 56f

    /** Room for a clip's picture beside the axis: the least any clip gets. */
    const val PICTURE_DP = 56f

    /** Room for an event's or a photo's picture beside the axis. */
    const val CARD_DP = 64f

    /** Clips are cut every minute or few; a damaged length must not fill the list. */
    private const val MOST_DP = 1_200f

    /** A clip whose length the camera has not read yet: recorderd cuts them every minute. */
    private const val CLIP_S = 60.0

    /** Clips follow each other with a second or so between their names. */
    private const val BREAK_S = 10L
    private const val TICK_MIN = 5
}
