package dtt.a800s.camera.logic

import dtt.a800s.camera.ClipIndex

/**
 * One clip as two files: the camera's own, and the one a player can seek in, which has a `sidx`
 * after the init segment ([Fmp4Index.seekable] writes exactly that file). This says which byte of
 * the camera's file each byte of the player's file is, so the player can be given the seekable
 * file while only the camera's bytes are on the phone, at the camera's own offsets.
 *
 * Offsets in the camera's file run to [end] (a cut tail is left out), in the player's file to [size].
 */
class ClipLayout private constructor(index: Fmp4Index.Index) {
    /** The init segment: the same bytes at the start of both files. */
    val initSize: Long = index.initSize
    val sidx: ByteArray = Fmp4Index.sidx(index)
    /** Where the first fragment starts in the player's file. */
    val headerSize: Long = initSize + sidx.size
    val end: Long = index.fragments.last().let { it.offset + it.size }
    val size: Long = end + sidx.size
    val durationS: Double = index.durationS

    /** Fragment starts in the camera's file, and their times in ms as the player counts them (`sidx` durations). */
    private val offsets = LongArray(index.fragments.size) { index.fragments[it].offset }
    private val timesMs = LongArray(index.fragments.size)
    /** Fragments a player can start from, and from which time on (their key frame's). */
    private val seekPoints: List<Pair<Int, Long>>

    init {
        val points = mutableListOf<Pair<Int, Long>>()
        var ticks = index.fragments.first().startTicks
        index.fragments.forEachIndexed { i, f ->
            timesMs[i] = ticks * 1000 / index.timescale
            if (i == 0) points += 0 to 0L else if (f.keyTicks != null) points += i to (ticks + f.keyTicks) * 1000 / index.timescale
            ticks += f.durationTicks
        }
        seekPoints = points
    }

    /** The camera's byte for byte [at] of the player's file; null inside the `sidx`, which the phone makes. */
    fun cameraOffset(at: Long): Long? = when {
        at < initSize -> at
        at < headerSize -> null
        else -> at - sidx.size
    }

    /** Where a player starts to read the camera's file to play from [ms]: the last key frame up to there. */
    fun seekOffset(ms: Long): Long = offsets[seekPoints.last { (i, at) -> i == 0 || at <= ms }.first]

    /** The end, in the camera's file, of what a player needs to play up to [ms]. */
    fun endOffset(ms: Long): Long = (1 until offsets.size).firstOrNull { timesMs[it] >= ms }?.let { offsets[it] } ?: end

    /** How far into the clip's time byte [offset] of the camera's file is, 0 to 1 (for the seek bar). */
    fun share(offset: Long): Float {
        if (offset >= end) return 1f
        val i = offsets.binarySearch(offset).let { if (it >= 0) it else -it - 2 }
        if (i < 0) return 0f
        val from = offsets[i]
        val to = if (i + 1 < offsets.size) offsets[i + 1] else end
        // Fragments are about equally long, so the count of them is the time.
        return ((i + (offset - from).toFloat() / (to - from)) / offsets.size).coerceIn(0f, 1f)
    }

    companion object {
        /** The layout for the camera's own index; null when the app cannot use it (then the whole file is fetched first). */
        fun of(ix: ClipIndex): ClipLayout? =
            if (ix.fragments.lastOrNull().let { it == null || it.offset + it.size > ix.sizeBytes }) null
            else of(Fmp4Index.Index(ix.trackId, ix.timescale, ix.initSize, ix.fragments))

        fun of(ix: Fmp4Index.Index): ClipLayout? {
            val f = ix.fragments
            if (f.isEmpty() || ix.hadSidx || !ix.fragmented || ix.timescale <= 0 || ix.initSize <= 0) return null
            // From the first fragment on, the player's file is the camera's: no byte of it may lie between.
            if (f.first().offset != ix.initSize || f.any { it.size <= 0 || it.durationTicks < 0 }) return null
            if (f.zipWithNext().any { (a, b) -> a.offset + a.size != b.offset }) return null
            // The sidx counts its references in 16 bits and their length in 32.
            if (ix.references.let { r -> r.size > 0xffff || r.zipWithNext().any { (a, b) -> b.ticks - a.ticks > 0xffff_ffffL } || ix.fragments.sumOf { it.durationTicks } - r.last().ticks > 0xffff_ffffL }) return null
            return try {
                ClipLayout(ix)
            } catch (e: Fmp4Index.Fmp4IndexException) {
                null
            }
        }
    }
}
