package dtt.a800s.ui.haptics

/**
 * The detents of a seek bar over [lengthMs]: a regular step ([stepMs]), the [marksMs] (an impact) and
 * both ends. [moveTo] says whether the finger's new place is worth a tick: it passed a detent or came
 * to an end, however many detents it jumped over.
 */
internal class SeekDetents(private val lengthMs: Long, marksMs: List<Long> = emptyList()) {
    private val stops: List<Long> = run {
        val step = stepMs(lengthMs)
        val marks = marksMs.filter { it in 1 until lengthMs }
        // A mark takes the place of a step right beside it: one tick there, not two.
        val steps = (step until lengthMs step step).filter { s -> marks.none { kotlin.math.abs(it - s) < step / 4 } }
        (steps + marks).distinct().sorted()
    }
    private var at: Long? = null

    /** Where the position is as the finger comes down. */
    fun start(ms: Long) { at = ms }

    fun moveTo(ms: Long): Boolean {
        val from = at
        at = ms
        if (from == null || from == ms || lengthMs <= 0) return false
        if (ms <= 0 || ms >= lengthMs) return from in 1 until lengthMs || (from <= 0) != (ms <= 0)
        return passed(from) != passed(ms)
    }

    private fun passed(ms: Long) = stops.count { it <= ms }

    companion object {
        /** More detents than this on a phone's width are a buzz rather than ticks. */
        private const val MOST = 24

        /** 5 s for a clip of up to two minutes, more for longer ones; 1 s for a very short one. */
        fun stepMs(lengthMs: Long): Long =
            if (lengthMs in 1..15_000) 1_000 else longArrayOf(5_000, 10_000, 30_000, 60_000).firstOrNull { lengthMs / it <= MOST } ?: 300_000
    }
}

/**
 * A list that scrolls under a fixed line (the Library timeline): a tick when a finger brings another
 * item to the line. A fling and the app's own scrolling are silent.
 */
internal class LineDetent<T : Any> {
    private var at: T? = null

    /** [item] is at the line; [dragged]: a finger is moving the list. */
    fun onItem(item: T?, dragged: Boolean): Boolean {
        if (item == null || item == at) return false
        val first = at == null
        at = item
        return dragged && !first
    }
}
