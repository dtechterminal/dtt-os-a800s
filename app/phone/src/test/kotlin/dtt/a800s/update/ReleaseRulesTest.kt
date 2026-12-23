package dtt.a800s.update

import dtt.a800s.camera.CameraState
import dtt.a800s.camera.Recording
import dtt.a800s.camera.RecordingMode
import dtt.a800s.camera.RecordingState
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** release.json parsing, version comparison, the APK certificate check and the camera counter rules. */
class ReleaseRulesTest {
    private val apk = FakeGitHub.bytes(5000)
    private val pkg = FakeGitHub.bytes(9000, 2)

    private fun gh(json: String?, withApk: Boolean = true, withPkg: Boolean = true): Pair<GitHubRelease, String?> {
        val g = FakeGitHub()
        g.releaseJson = json
        if (withApk) g.assets["dtt-a800s-full-1.2.0.apk"] = apk
        if (withPkg) g.assets["dtt-dashcam-1.2.0.dttpkg"] = pkg
        return assertNotNull(ReleaseIndexParser.gitHubRelease(g.releaseApiJson())) to json
    }

    private fun parse(json: String, withApk: Boolean = true, withPkg: Boolean = true): ReleaseIndexParser.Result {
        val (rel, _) = gh(json, withApk, withPkg)
        return ReleaseIndexParser.parse(json, rel)
    }

    @Test
    fun parsesTheIndexAndResolvesAssetUrls() {
        val r = assertIs<ReleaseIndexParser.Result.Parsed>(parse(FakeGitHub.releaseJson(apk, pkg)))
        assertEquals(emptyList(), r.problems)
        val i = r.index
        assertEquals("v1.2.0", i.tag)
        assertEquals("1.2.0", i.version)
        assertEquals("2026-12-20T12:00:00Z", i.publishedAt)
        val a = i.app.single()
        assertEquals("full", a.flavor)
        assertEquals("dtt.a800s", a.packageName)
        assertEquals(10200L, a.versionCode)
        assertEquals(FakeGitHub.sha(apk), a.sha256)
        assertEquals(FakeGitHub.CERT_RELEASE, a.certSha256)
        assertEquals("https://github.com/dtechterminal/dtt-os-a800s/releases/download/v1.2.0/dtt-a800s-full-1.2.0.apk", a.url)
        val c = assertNotNull(i.camera)
        assertEquals(42, c.counter)
        assertEquals(40, c.minCounter)
        assertEquals("b5b793aaa3814bcc", c.releaseKeyId)
        assertEquals("reboot", c.scope)
        assertEquals(9000L, c.size)
    }

    @Test
    fun unknownFieldsAreIgnored() {
        val json = FakeGitHub.releaseJson(apk, pkg, extra = ""","signing":{"x":1},"future":[1,2]""")
        val r = assertIs<ReleaseIndexParser.Result.Parsed>(parse(json))
        assertEquals(1, r.index.app.size)
        assertNotNull(r.index.camera)
    }

    @Test
    fun unknownFormatIgnoresTheRelease() {
        assertIs<ReleaseIndexParser.Result.Ignored>(parse(FakeGitHub.releaseJson(apk, pkg, format = 2)))
        assertIs<ReleaseIndexParser.Result.Ignored>(parse("""{"tag":"v1","version":"1"}"""), "no format")
        assertIs<ReleaseIndexParser.Result.Ignored>(parse("not json"))
        assertIs<ReleaseIndexParser.Result.Ignored>(parse("""[1,2]"""))
    }

    @Test
    fun missingAssetsDropOnlyTheirEntry() {
        val noApk = assertIs<ReleaseIndexParser.Result.Parsed>(parse(FakeGitHub.releaseJson(apk, pkg), withApk = false))
        assertEquals(emptyList(), noApk.index.app)
        assertNotNull(noApk.index.camera)
        assertTrue(noApk.problems.single().contains("not attached"))
        val noPkg = assertIs<ReleaseIndexParser.Result.Parsed>(parse(FakeGitHub.releaseJson(apk, pkg), withPkg = false))
        assertNull(noPkg.index.camera)
        assertEquals(1, noPkg.index.app.size)
    }

    @Test
    fun malformedEntriesAreDropped() {
        val good = FakeGitHub.releaseJson(apk, pkg)
        val badSha = good.replace(FakeGitHub.sha(apk), "abc")
        assertEquals(emptyList(), assertIs<ReleaseIndexParser.Result.Parsed>(parse(badSha)).index.app)
        val badCert = FakeGitHub.releaseJson(apk, pkg, cert = "zz")
        assertEquals(emptyList(), assertIs<ReleaseIndexParser.Result.Parsed>(parse(badCert)).index.app)
        val badMin = FakeGitHub.releaseJson(apk, pkg, counter = 40, minCounter = 41)
        assertNull(assertIs<ReleaseIndexParser.Result.Parsed>(parse(badMin)).index.camera)
        val noMin = good.replace(""""min_counter":40,""", "")
        assertNull(assertIs<ReleaseIndexParser.Result.Parsed>(parse(noMin)).index.camera)
        val wrongSize = good.replace(""""size":${apk.size}""", """"size":${apk.size + 1}""")
        assertEquals(emptyList(), assertIs<ReleaseIndexParser.Result.Parsed>(parse(wrongSize)).index.app, "size differs from the GitHub asset")
        val pathName = good.replace("dtt-dashcam-1.2.0.dttpkg\",\"sha256", "../x\",\"sha256")
        assertNull(assertIs<ReleaseIndexParser.Result.Parsed>(parse(pathName)).index.camera)
        val upper = good.replace(FakeGitHub.sha(pkg), FakeGitHub.sha(pkg).uppercase())
        assertEquals(FakeGitHub.sha(pkg), assertIs<ReleaseIndexParser.Result.Parsed>(parse(upper)).index.camera?.sha256, "hex is case-folded")
    }

    @Test
    fun gitHubReleaseNeedsTagAndHttpsUrls() {
        assertNull(ReleaseIndexParser.gitHubRelease("""{"name":"x"}"""))
        val r = assertNotNull(ReleaseIndexParser.gitHubRelease("""{"tag_name":"v1","assets":[{"name":"a","browser_download_url":"http://x/a","size":1},{"name":"b","browser_download_url":"https://x/b","size":2}]}"""))
        assertEquals(setOf("b"), r.assets.keys)
    }

    @Test
    fun versionComparison() {
        assertTrue(Versions.newer("0.3.0", "0.2.4"))
        assertTrue(Versions.newer("1.10", "1.9"))
        assertTrue(Versions.newer("v1.2.0", "1.1.9"))
        assertTrue(Versions.newer("1.2.0", "1.2.0-rc1"), "a release is newer than its pre-release")
        assertEquals(0, Versions.compare("1.2", "1.2.0"))
        assertEquals(false, Versions.newer("0.2", "0.2.1"))
        assertEquals(false, Versions.newer("0.2.4", "0.2.4"))
    }

    private fun release(code: Long = 10200, cert: String = FakeGitHub.CERT_RELEASE) =
        AppRelease("full", "dtt.a800s", code, "1.2.0", "a.apk", "0".repeat(64), 1, cert, "https://x/a.apk")

    @Test
    fun appPickByFlavourPackageAndVersionCode() {
        val idx = ReleaseIndex("v1", "1", app = listOf(release(), release().copy(flavor = "live", packageName = "dtt.a800s.live", versionCode = 10201)))
        assertEquals(10200L, AppUpdateRules.pick(idx, "full", "dtt.a800s", 1)?.versionCode)
        assertEquals(10201L, AppUpdateRules.pick(idx, "live", "dtt.a800s.live", 1)?.versionCode)
        assertNull(AppUpdateRules.pick(idx, "full", "dtt.a800s", 10200), "same version code")
        assertNull(AppUpdateRules.pick(idx, "full", "dtt.a800s", 10300), "installed is newer")
        assertNull(AppUpdateRules.pick(idx, "full", "dtt.a800s.e2e", 1), "another package (a test build)")
    }

    @Test
    fun certCheck() {
        val rel = release()
        val rotated = CertCheck.ApkFacts("dtt.a800s", 10200, listOf(FakeGitHub.CERT_DEBUG, FakeGitHub.CERT_RELEASE), false)
        assertEquals(CertCheck.Result.Ok, CertCheck.check(rotated, FakeGitHub.CERT_DEBUG, rel), "debug → release rotation")
        assertEquals(CertCheck.Result.Ok, CertCheck.check(rotated.copy(history = listOf(FakeGitHub.CERT_RELEASE)), FakeGitHub.CERT_RELEASE, rel), "already on the release cert")
        val stranger = "a".repeat(64)
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated, stranger, rel), "history lacks the installed cert")
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated.copy(history = listOf(FakeGitHub.CERT_DEBUG)), FakeGitHub.CERT_DEBUG, rel), "current cert is not cert_sha256")
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated.copy(history = listOf(FakeGitHub.CERT_RELEASE, FakeGitHub.CERT_DEBUG)), FakeGitHub.CERT_DEBUG, rel), "rotated the wrong way")
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated.copy(multipleSigners = true), FakeGitHub.CERT_DEBUG, rel))
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated.copy(packageName = "evil"), FakeGitHub.CERT_DEBUG, rel))
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated.copy(versionCode = 1), FakeGitHub.CERT_DEBUG, rel))
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated.copy(history = emptyList()), FakeGitHub.CERT_DEBUG, rel), "unsigned")
        assertIs<CertCheck.Result.Refused>(CertCheck.check(null, FakeGitHub.CERT_DEBUG, rel), "not an APK")
        assertIs<CertCheck.Result.Refused>(CertCheck.check(rotated, null, rel), "installed cert unknown")
        assertEquals(CertCheck.Result.Ok, CertCheck.check(rotated.copy(history = rotated.history.map { it.uppercase() }), FakeGitHub.CERT_DEBUG.uppercase(), rel))
    }

    @Test
    fun counterRules() {
        val c = CameraRelease("1.2.0", 42, 40, "p", "0".repeat(64), 1, "b5b793aaa3814bcc", "reboot", "https://x/p")
        assertEquals(CameraEligibility.Eligible, CameraUpdateRules.eligibility(41, c))
        assertEquals(CameraEligibility.Eligible, CameraUpdateRules.eligibility(40, c), "at the floor")
        assertEquals(CameraEligibility.UpToDate, CameraUpdateRules.eligibility(42, c))
        assertEquals(CameraEligibility.UpToDate, CameraUpdateRules.eligibility(50, c))
        assertEquals(CameraEligibility.TooOld(39, 40), CameraUpdateRules.eligibility(39, c))
        assertEquals(CameraEligibility.TooOld(0, 40), CameraUpdateRules.eligibility(0, c), "no counter reported")
        assertTrue(UpdateWords.tooOld(39, 40).contains("another way"))
    }

    @Test
    fun uploadWaitsForEventClipsAndClipDownloads() {
        val rec = Recording(RecordingState.RECORDING, RecordingMode.NORMAL, true, null, eventActive = false)
        assertNull(CameraUpdateRules.uploadBlocked(CameraState(recording = rec), 0))
        assertNotNull(CameraUpdateRules.uploadBlocked(CameraState(recording = rec.copy(eventActive = true)), 0))
        assertNotNull(CameraUpdateRules.uploadBlocked(CameraState(recording = rec), 1))
        assertNull(CameraUpdateRules.uploadBlocked(null, 0))
    }

    @Test
    fun dataUse() {
        assertEquals(DownloadPolicy.Decision.Go, DownloadPolicy.decide(Net.UNMETERED, false, dataSaverOn = true), "Wi-Fi: Data Saver doesn't apply")
        assertIs<DownloadPolicy.Decision.Wait>(DownloadPolicy.decide(Net.METERED, false, false), "mobile data off by default")
        assertEquals(DownloadPolicy.Decision.Go, DownloadPolicy.decide(Net.METERED, true, false))
        assertIs<DownloadPolicy.Decision.Wait>(DownloadPolicy.decide(Net.METERED, true, true), "Data Saver wins")
        assertIs<DownloadPolicy.Decision.Wait>(DownloadPolicy.decide(Net.NONE, true, false))
    }

    @Test
    fun checkCadence() {
        val h = 3600_000L
        val t = 1_800_000_000_000L
        assertNull(CheckPolicy.skip(CheckPolicy.Trigger.START, null, null, t))
        assertNotNull(CheckPolicy.skip(CheckPolicy.Trigger.START, t - 5 * h, null, t), "at most every 6 h on start")
        assertNull(CheckPolicy.skip(CheckPolicy.Trigger.START, t - 6 * h, null, t))
        assertNotNull(CheckPolicy.skip(CheckPolicy.Trigger.SCHEDULED, t - 19 * h, null, t))
        assertNull(CheckPolicy.skip(CheckPolicy.Trigger.MANUAL, t - 2 * 60_000, null, t))
        assertNotNull(CheckPolicy.skip(CheckPolicy.Trigger.MANUAL, t - 10_000, null, t))
        assertNotNull(CheckPolicy.skip(CheckPolicy.Trigger.MANUAL, null, t + 1, t), "GitHub's limit holds for Check now too")
        assertEquals(t + 30_000, CheckPolicy.limitedUntil(30, null, null, t, 1), "retry-after")
        assertEquals(t + 600_000, CheckPolicy.limitedUntil(null, 0, (t + 600_000) / 1000, t, 1), "x-ratelimit-reset")
        assertEquals(t + h, CheckPolicy.limitedUntil(null, 5, null, t, 1), "a secondary limit without headers")
    }
}
