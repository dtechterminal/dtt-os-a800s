package dtt.a800s.camera.logic

import java.util.TreeMap

/** Which bytes of a file are here: runs of `[start, end)`, joined where they touch. Not thread safe. */
class ByteRanges(runs: Iterable<Pair<Long, Long>> = emptyList()) {
    /** Start to end of each run. */
    private val runs = TreeMap<Long, Long>()

    init {
        for ((start, end) in runs) add(start, end)
    }

    val list: List<Pair<Long, Long>> get() = runs.map { it.key to it.value }
    val total: Long get() = runs.entries.sumOf { it.value - it.key }

    fun add(start: Long, end: Long) {
        if (end <= start) return
        var from = start
        var to = end
        runs.floorEntry(start)?.takeIf { it.value >= start }?.let { from = it.key; to = maxOf(to, it.value) }
        while (true) {
            val next = runs.ceilingEntry(from)?.takeIf { it.key <= to } ?: break
            to = maxOf(to, next.value)
            runs.remove(next.key)
        }
        runs[from] = to
    }

    /** Where the bytes that are here from [at] on end; [at] itself when that byte is missing. */
    fun endFrom(at: Long): Long = runs.floorEntry(at)?.value?.takeIf { it > at } ?: at

    /** The first missing run at or after [from] and before [end]; null when nothing is missing. */
    fun gap(from: Long, end: Long): Pair<Long, Long>? {
        val start = endFrom(from)
        if (start >= end) return null
        return start to minOf(end, runs.higherKey(start) ?: end)
    }
}
