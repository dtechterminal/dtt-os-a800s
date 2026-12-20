package dtt.a800s

import dtt.a800s.live.LiveCatchUp
import org.testng.annotations.Test
import kotlin.test.assertEquals

/** After a gap the live picture picks up at the next key frame instead of replaying backlog. */
class LiveCatchUpTest {
    /** Frames at 30 fps: stream time, arrival time, key every [gop]. Returns which were dropped. */
    private fun LiveCatchUp.feed(frames: List<Triple<Long, Long, Boolean>>): List<Long> =
        frames.filter { (t, at, key) -> drop(t, at, key) }.map { it.first }

    private fun steady(from: Long, n: Int, lag: Long, gop: Int = 30) =
        (0 until n).map { i -> val t = from + i * 33L; Triple(t, t + lag, (t / 33) % gop == 0L) }

    @Test
    fun jitterIsNotBacklog() {
        val c = LiveCatchUp()
        val frames = steady(0, 300, 80).mapIndexed { i, (t, at, k) -> Triple(t, at + (i % 7) * 120, k) } // up to 720 ms jitter
        assertEquals(emptyList(), c.feed(frames))
    }

    @Test
    fun aBurstAfterAStallIsSkippedToTheNextKeyFrame() {
        val c = LiveCatchUp()
        assertEquals(emptyList(), c.feed(steady(0, 50, 80))) // 1.65 s live, key frames every 30
        // The recorder stalls 2.7 s; then its backlog arrives about a frame a millisecond.
        val burstStart = 50 * 33L
        val stallEnd = burstStart + 2_700
        val burst = (0 until 82).map { i -> val t = burstStart + i * 33L; Triple(t, stallEnd + 80 + i, (t / 33) % 30 == 0L) }
        val dropped = c.feed(burst)
        // Frames more than 1 s late are dropped until a key frame comes; the key frame resyncs.
        val firstKey = burst.first { it.third && it.second - it.first > 1_080 }.first
        assertEquals(burst.filter { !it.third && it.first < firstKey }.map { it.first }, dropped)
        assertEquals(true, dropped.isNotEmpty())
    }

    @Test
    fun aStreamWhoseTimesJumpResyncsAtTheKeyFrameAndStaysThere() {
        // camweb's RTSP path folds a long gap into one frame time: every later frame looks 3 s late.
        val c = LiveCatchUp()
        c.feed(steady(0, 30, 50))
        val after = steady(35 * 33L, 120, 3_050)
        val dropped = c.feed(after)
        val key = after.first { it.third }.first
        assertEquals(after.filter { it.first < key }.map { it.first }, dropped, "only up to the first key frame")
    }

    @Test
    fun resetForgetsTheOldTimes() {
        val c = LiveCatchUp()
        c.feed(steady(0, 30, 50))
        c.reset()
        assertEquals(emptyList(), c.feed(steady(0, 30, 5_000)), "a new stream starts from zero")
    }
}
