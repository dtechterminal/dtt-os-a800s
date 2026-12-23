package dtt.a800s.update

import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.nio.file.Files
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** GitHub's answers (404 quietly, ETag, rate limits, unknown formats) and resumable, checked downloads. */
class FetchTest {
    private val t0 = 1_800_000_000_000L
    private val pkg = FakeGitHub.bytes(200_000, 3)
    private val apk = FakeGitHub.bytes(50_000, 4)

    private fun hub() = FakeGitHub().apply {
        releaseJson = FakeGitHub.releaseJson(apk, pkg)
        assets["dtt-a800s-full-1.2.0.apk"] = apk
        assets["dtt-dashcam-1.2.0.dttpkg"] = pkg
    }

    @Test
    fun noReleaseYetIsQuiet() = runTest {
        val gh = hub().apply { latestStatus = 404; latestHeaders = emptyMap() }
        val c = ReleaseChecker(gh, gh.slug) { t0 }
        val (r, note) = c.check(UpdateRecord(), CheckPolicy.Trigger.SCHEDULED)
        assertEquals(UpdateRecord.Outcome.NO_RELEASES, r.lastOutcome)
        assertEquals(0, r.failures, "not an error")
        assertNull(r.notBeforeMs)
        assertNull(r.index)
        assertNull(note)
        assertEquals("No releases yet", UpdateCards.checkLine(r, UpdateProgress()).substringAfter(" · "))
        assertEquals(1, gh.gets.size, "one request, nothing else fetched")
        assertEquals("application/vnd.github+json", gh.gets.single().second["Accept"])
    }

    @Test
    fun aReleaseIsReadThenRevalidatedWithItsETag() = runTest {
        val gh = hub()
        var now = t0
        val c = ReleaseChecker(gh, gh.slug) { now }
        val (r1, _) = c.check(UpdateRecord(), CheckPolicy.Trigger.MANUAL)
        assertEquals(UpdateRecord.Outcome.FOUND, r1.lastOutcome)
        assertEquals("\"r1\"", r1.etag)
        assertEquals("v1.2.0", r1.index?.tag)
        assertEquals(listOf(gh.latest, gh.url("release.json")), gh.gets.map { it.first })
        now += 2 * 60_000
        val (r2, _) = c.check(r1, CheckPolicy.Trigger.MANUAL)
        assertEquals("\"r1\"", gh.gets.last().second["If-None-Match"])
        assertEquals(3, gh.gets.size, "a 304 costs no release.json fetch")
        assertEquals(r1.index, r2.index)
        assertEquals(now, r2.lastCheckMs)
    }

    @Test
    fun rateLimitIsRespected() = runTest {
        val gh = hub().apply { latestStatus = 403; latestHeaders = mapOf("x-ratelimit-remaining" to "0", "x-ratelimit-reset" to "${(t0 + 1_800_000) / 1000}") }
        val c = ReleaseChecker(gh, gh.slug) { t0 }
        val (r, _) = c.check(UpdateRecord(), CheckPolicy.Trigger.SCHEDULED)
        assertEquals(UpdateRecord.Outcome.LIMITED, r.lastOutcome)
        assertEquals(t0 + 1_800_000, r.notBeforeMs)
        val (again, why) = c.check(r.copy(lastCheckMs = t0 - 86_400_000), CheckPolicy.Trigger.MANUAL)
        assertNotNull(why, "no request before the reset")
        assertEquals(1, gh.gets.size)
        assertEquals(r.notBeforeMs, again.notBeforeMs)
    }

    @Test
    fun unknownFormatAndMissingIndexAreIgnored() = runTest {
        val gh = hub().apply { releaseJson = FakeGitHub.releaseJson(apk, pkg, format = 9) }
        val (r, _) = ReleaseChecker(gh, gh.slug) { t0 }.check(UpdateRecord(), CheckPolicy.Trigger.MANUAL)
        assertEquals(UpdateRecord.Outcome.IGNORED, r.lastOutcome)
        assertNull(r.index)
        assertTrue(r.ignoredReason!!.contains("format 9"))
        val none = hub().apply { releaseJson = null }
        val (r2, _) = ReleaseChecker(none, none.slug) { t0 }.check(UpdateRecord(), CheckPolicy.Trigger.MANUAL)
        assertEquals(UpdateRecord.Outcome.IGNORED, r2.lastOutcome)
        assertTrue(r2.ignoredReason!!.contains("no release.json"))
    }

    @Test
    fun serverErrorsCountAsFailures() = runTest {
        val gh = hub().apply { latestStatus = 502 }
        val (r, _) = ReleaseChecker(gh, gh.slug) { t0 }.check(UpdateRecord(failures = 1), CheckPolicy.Trigger.SCHEDULED)
        assertEquals(UpdateRecord.Outcome.FAILED, r.lastOutcome)
        assertEquals(2, r.failures)
    }

    @Test
    fun downloadResumesWithRangeAndIfRange() = runTest {
        val gh = hub().apply { dropAfter = 70_000 }
        val dir = Files.createTempDirectory("upd").toFile()
        val dest = java.io.File(dir, "camera.dttpkg")
        val f = PackageFetcher(gh, kotlinx.coroutines.Dispatchers.Unconfined)
        val first = f.fetch(gh.url("dtt-dashcam-1.2.0.dttpkg"), dest, pkg.size.toLong(), FakeGitHub.sha(pkg))
        assertEquals(PackageFetcher.Outcome.Failed("network", retry = true), first)
        assertEquals(70_000L, f.have(dest), "the bytes so far stay on the phone")
        assertFalse(dest.exists())
        gh.dropAfter = null
        val second = assertIs<PackageFetcher.Outcome.Done>(f.fetch(gh.url("dtt-dashcam-1.2.0.dttpkg"), dest, pkg.size.toLong(), FakeGitHub.sha(pkg)))
        assertEquals(Triple(gh.url("dtt-dashcam-1.2.0.dttpkg"), 70_000L, "\"a1\""), gh.opens.last(), "Range from 70 000 with the stored ETag")
        assertTrue(second.file.readBytes().contentEquals(pkg))
        assertFalse(PackageFetcher.partOf(dest).exists())
        assertFalse(PackageFetcher.tagOf(dest).exists())
        // A finished file costs nothing next time.
        val n = gh.opens.size
        assertIs<PackageFetcher.Outcome.Done>(f.fetch(gh.url("dtt-dashcam-1.2.0.dttpkg"), dest, pkg.size.toLong(), FakeGitHub.sha(pkg)))
        assertEquals(n, gh.opens.size)
    }

    @Test
    fun aServerWithoutRangesStartsOver() = runTest {
        val gh = hub().apply { dropAfter = 10_000 }
        val dir = Files.createTempDirectory("upd").toFile()
        val dest = java.io.File(dir, "a.apk")
        val f = PackageFetcher(gh, kotlinx.coroutines.Dispatchers.Unconfined)
        f.fetch(gh.url("dtt-a800s-full-1.2.0.apk"), dest, apk.size.toLong(), FakeGitHub.sha(apk))
        gh.dropAfter = null
        gh.ignoreRange = true
        assertIs<PackageFetcher.Outcome.Done>(f.fetch(gh.url("dtt-a800s-full-1.2.0.apk"), dest, apk.size.toLong(), FakeGitHub.sha(apk)))
        assertTrue(dest.readBytes().contentEquals(apk), "the 200 replaced the partial file instead of being appended")
    }

    @Test
    fun aChangedFileOnTheServerIsNotSpliced() = runTest {
        val gh = hub().apply { dropAfter = 10_000 }
        val dir = Files.createTempDirectory("upd").toFile()
        val dest = java.io.File(dir, "a.apk")
        val f = PackageFetcher(gh, kotlinx.coroutines.Dispatchers.Unconfined)
        f.fetch(gh.url("dtt-a800s-full-1.2.0.apk"), dest, apk.size.toLong(), FakeGitHub.sha(apk))
        gh.dropAfter = null
        gh.assetEtag = "\"a2\"" // If-Range no longer matches: the server sends the whole file
        assertIs<PackageFetcher.Outcome.Done>(f.fetch(gh.url("dtt-a800s-full-1.2.0.apk"), dest, apk.size.toLong(), FakeGitHub.sha(apk)))
        assertEquals(10_000L, gh.opens.last().second, "asked for the rest, got the whole file")
        assertTrue(dest.readBytes().contentEquals(apk))
    }

    @Test
    fun aWrongHashOrSizeIsThrownAway() = runTest {
        val gh = hub()
        val dir = Files.createTempDirectory("upd").toFile()
        val dest = java.io.File(dir, "a.apk")
        val f = PackageFetcher(gh, kotlinx.coroutines.Dispatchers.Unconfined)
        assertEquals(PackageFetcher.Outcome.Failed("bad_hash", retry = true), f.fetch(gh.url("dtt-a800s-full-1.2.0.apk"), dest, apk.size.toLong(), "0".repeat(64)))
        assertFalse(dest.exists())
        assertEquals(0L, f.have(dest), "nothing kept")
        assertEquals(PackageFetcher.Outcome.Failed("incomplete", retry = true), f.fetch(gh.url("dtt-a800s-full-1.2.0.apk"), dest, apk.size + 10L, FakeGitHub.sha(apk)))
        assertEquals(PackageFetcher.Outcome.Failed("size", retry = true), f.fetch(gh.url("dtt-dashcam-1.2.0.dttpkg"), java.io.File(dir, "p"), 100, FakeGitHub.sha(pkg)))
        assertEquals(PackageFetcher.Outcome.Failed("not_found", retry = true), f.fetch(gh.url("missing"), java.io.File(dir, "m"), 100, FakeGitHub.sha(pkg)))
    }
}
