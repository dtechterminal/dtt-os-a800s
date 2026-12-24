package dtt.a800s.update

import dtt.a800s.TestRig
import dtt.a800s.camera.UpdateState
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.connection.LinkProgress
import dtt.a800s.connection.Want
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * The whole update flow against the simulated camera and a scripted GitHub: download, upload
 * (with resume and the event/clip-download pause), "Install now", and the install's outcome;
 * and the app's own update with fakes for PackageManager and PackageInstaller.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class UpdatesFlowTest {
    private val pkg = FakeGitHub.bytes(2_000_000, 5) // four 512 KiB chunks on the fake camera
    private val apk = FakeGitHub.bytes(40_000, 6)

    class FakeNotifier : UpdateNotifier {
        val calls = mutableListOf<String>()
        /** The app's notification slot: what it shows now, null once cancelled. */
        var app: String? = null
        override fun cameraReady(version: String, scope: String) { calls += "ready $version" }
        override fun cameraResult(job: CameraJob) { calls += "result ${job.stage} ${job.code}" }
        override fun cancelCamera() { calls += "cancel camera" }
        override fun appNeedsPermission() { calls += "permission"; app = calls.last() }
        override fun appNeedsUser(label: String, versionName: String, confirm: Any?) { calls += "confirm $versionName"; app = calls.last() }
        override fun appFailed(label: String, detail: String) { calls += "app failed: $detail"; app = calls.last() }
        override fun cancelApp() { app = null }
    }

    class FakeAppSide : AppSide {
        var facts: (File) -> CertCheck.ApkFacts? = { CertCheck.ApkFacts("dtt.a800s", 10200, listOf(FakeGitHub.CERT_DEBUG, FakeGitHub.CERT_RELEASE), false) }
        var allowed = true
        var onScreen = false
        val installed = mutableListOf<Pair<String, Long>>()
        override fun targets() = listOf(AppTarget("full", "dtt.a800s", 1, "0.1.0", "DTT Dashcam app"))
        override fun inspect(apk: File) = facts(apk)
        override fun installedCert(packageName: String) = FakeGitHub.CERT_DEBUG
        override fun canInstall() = allowed
        override fun foreground() = onScreen
        override fun install(apk: File, release: AppRelease) { installed += release.packageName to apk.length() }
        /** PackageInstaller's sessions of ours. */
        val sessions = mutableListOf<InstallSession>()
        override fun installSessions(packageName: String) = sessions.toList()
        override fun abandonSession(id: Int) { sessions.removeAll { it.id == id } }
    }

    private inner class Rig(
        val scope: TestScope, withApk: Boolean = false, withPkg: Boolean = true, counter: Int = 42, minCounter: Int = 40,
        val store: MemoryUpdateStore = MemoryUpdateStore(),
        val dir: File = Files.createTempDirectory("dtt-upd").toFile(),
    ) {
        val cam = TestRig(scope)
        val gh = FakeGitHub().apply {
            releaseJson = FakeGitHub.releaseJson(apk.takeIf { withApk }, pkg.takeIf { withPkg }, counter = counter, minCounter = minCounter)
            if (withApk) assets["dtt-a800s-full-1.2.0.apk"] = apk
            if (withPkg) assets["dtt-dashcam-1.2.0.dttpkg"] = pkg
        }
        val app = FakeAppSide()
        val notifier = FakeNotifier()
        val linkProgress = LinkProgress()
        val clipDownloads = MutableStateFlow(0)
        var net = NetInfo(Net.UNMETERED, false)
        var needsNetwork = 0
        val updates = Updates(
            gh, store, dir, app, cam.fake, cam.manager, linkProgress, clipDownloads, notifier, { net },
            scope.backgroundScope, { 1_800_000_000_000L + scope.testScheduler.currentTime }, gh.slug, Dispatchers.Unconfined,
        ).also { it.onNeedsNetwork = { _, _ -> needsNetwork++ } }
        val sha = FakeGitHub.sha(pkg)
        val job get() = updates.record.value.camera

        suspend fun connect(installed: Pair<String, Int>? = "1.1.0" to 41) {
            cam.pairDirectly()
            installed?.let { (v, c) -> cam.fake.setInstalled(v, c) }
            updates.start()
            cam.manager.want(Want.UI)
            scope.advanceTimeBy(1_000)
        }
    }

    @Test
    fun cameraPackageGoesToTheCameraAndInstallsOnlyOnTheTap() = runTest {
        val r = Rig(this)
        r.connect()
        assertEquals(41, r.updates.record.value.cameraCounter, "read from GET /update on connect")
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        runCurrent()
        assertEquals(CameraJob.Stage.UPLOADING, r.job?.stage)
        advanceTimeBy(200)
        assertEquals(Updates.SEGMENT, r.linkProgress.segments.value.single().id, "progress on the link notification")
        advanceTimeBy(2_000)
        assertEquals(CameraJob.Stage.READY, r.job?.stage)
        assertEquals(listOf("ready 1.2.0"), r.notifier.calls)
        assertTrue(r.linkProgress.segments.value.isEmpty())
        assertEquals(UpdateState.VERIFIED, r.cam.fake.updateStatus().state)
        val card = assertNotNull(UpdateCards.home(r.updates.record.value, r.updates.progress.value))
        assertEquals(HomeUpdateCard.Action.INSTALL_CAMERA, card.action)
        assertTrue(card.detail.contains("about a minute without recording"))
        // Nothing installs by itself.
        advanceTimeBy(60_000)
        assertEquals(CameraJob.Stage.READY, r.job?.stage)
        assertEquals(UpdateState.VERIFIED, r.cam.fake.updateStatus().state)

        r.updates.installCamera()
        runCurrent()
        assertEquals(CameraJob.Stage.INSTALLING, r.job?.stage)
        assertEquals("1.1.0", r.job?.fromVersion)
        advanceTimeBy(1_600)
        assertEquals(CameraJob.Stage.RESTARTING, r.job?.stage)
        advanceTimeBy(2_100)
        assertEquals(CameraJob.Stage.DONE, r.job?.stage)
        assertEquals(42, r.cam.fake.updateStatus().currentCounter)
        assertEquals("result DONE null", r.notifier.calls.last())
        assertFalse(File(r.dir, "camera-${r.sha.take(16)}.dttpkg").exists(), "the package is removed after the install")
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun anInterruptedUploadResumesWhereTheCameraLeftOff() = runTest {
        val r = Rig(this)
        r.connect()
        val seen = mutableListOf<Float>()
        backgroundScope.launch { r.updates.progress.collect { p -> p.cameraUpload?.let { seen += it } } }
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(320) // two chunks
        val held = r.cam.fake.updateReceivedBytes(r.sha)
        assertEquals(2 * 512L * 1024, held)
        r.cam.link.dropAll() // out of range
        advanceTimeBy(50)
        assertEquals(CameraJob.Stage.DOWNLOADED, r.job?.stage, "back to waiting, the package still on the phone")
        assertEquals(held, r.cam.fake.updateReceivedBytes(r.sha), "the camera keeps what it received")
        assertTrue(r.linkProgress.segments.value.isEmpty())
        seen.clear()
        advanceTimeBy(3_000) // the manager reconnects on its own
        assertEquals(held.toFloat() / pkg.size, seen.first(), "the upload starts at the camera's offset")
        advanceTimeBy(2_000)
        assertEquals(CameraJob.Stage.READY, r.job?.stage)
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun noUploadWhileAnEventClipIsWrittenOrClipsAreSaved() = runTest {
        val r = Rig(this)
        r.connect()
        r.cam.fake.setEventActive(true)
        runCurrent()
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.DOWNLOADED, r.job?.stage)
        assertNotNull(r.updates.progress.value.uploadBlocked)
        assertEquals(0L, r.cam.fake.updateReceivedBytes(r.sha))
        r.cam.fake.setEventActive(false)
        r.clipDownloads.value = 1
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.DOWNLOADED, r.job?.stage, "a clip download holds it too")
        r.clipDownloads.value = 0
        advanceTimeBy(200)
        assertEquals(CameraJob.Stage.UPLOADING, r.job?.stage)
        // A clip download starting mid-upload pauses it again.
        r.clipDownloads.value = 1
        runCurrent()
        assertEquals(CameraJob.Stage.DOWNLOADED, r.job?.stage)
        r.clipDownloads.value = 0
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.READY, r.job?.stage)
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun aFallbackIsReportedAsRolledBack() = runTest {
        val r = Rig(this)
        r.connect()
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        r.cam.fake.nextInstallOutcome = "rolled_back"
        r.updates.installCamera()
        advanceTimeBy(4_000)
        assertEquals(CameraJob.Stage.ROLLED_BACK, r.job?.stage)
        assertEquals("rolled_back", r.job?.code)
        assertEquals(41, r.cam.fake.updateStatus().currentCounter)
        assertEquals("result ROLLED_BACK rolled_back", r.notifier.calls.last())
        assertTrue(UpdateWords.cameraResult(r.job!!).second.contains("DTT Dashcam 1.1.0"))
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun aFailedInstallKeepsTheCode() = runTest {
        val r = Rig(this)
        r.connect()
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        r.cam.fake.nextInstallOutcome = "io"
        r.updates.installCamera()
        advanceTimeBy(4_000)
        assertEquals(CameraJob.Stage.FAILED, r.job?.stage)
        assertEquals("io", r.job?.code)
        r.updates.dismissCameraResult()
        assertNull(r.job)
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun theCameraRefusingThePackageEndsIt() = runTest {
        val r = Rig(this)
        r.connect()
        // Updated another way after the phone read the status: the camera refuses (rollback).
        r.cam.fake.setInstalled("1.2.0", 42)
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.FAILED, r.job?.stage)
        assertEquals("rollback", r.job?.code)
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun aCameraBelowTheFloorIsNotSentThePackage() = runTest {
        val r = Rig(this)
        r.connect("1.0.0" to 30)
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        assertNull(r.job)
        assertTrue(r.gh.opens.isEmpty(), "nothing downloaded")
        assertEquals(CameraEligibility.TooOld(30, 40), CameraUpdateRules.eligibility(r.updates.record.value.cameraCounter!!, r.updates.record.value.index!!.camera!!))
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun aCameraThatIsNotArmedIsNotSentThePackageAndSaysWhy() = runTest {
        val r = Rig(this)
        r.cam.fake.armed = false
        r.connect()
        assertEquals(false, r.updates.progress.value.cameraStatus?.armed, "read from GET /update on connect")
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.DOWNLOADED, r.job?.stage, "downloaded, kept, not sent")
        assertEquals("not_armed", r.job?.code)
        assertEquals(0, r.cam.fake.updateReceivedBytes(r.sha), "not a byte uploaded")
        assertEquals(UpdateState.IDLE, r.cam.fake.updateStatus().state)
        assertEquals(Updates.SETUP_WORDS, r.updates.progress.value.message)
        val card = assertNotNull(UpdateCards.home(r.updates.record.value, r.updates.progress.value))
        assertEquals(Updates.SETUP_TITLE, card.title)
        assertNull(card.action)
        assertTrue(card.detail.contains("SD card"))
        assertEquals(Updates.SETUP_WORDS, UpdateCards.cameraLine(r.job!!, r.updates.record.value, r.updates.progress.value))
        assertTrue(r.notifier.calls.none { it.startsWith("result") }, "not a failure: ${r.notifier.calls}")
        assertTrue(File(r.dir, "camera-${r.sha.take(16)}.dttpkg").exists(), "the package waits on the phone")
        // After the card setup the next connection sends it.
        r.cam.manager.release(Want.UI)
        advanceTimeBy(15_000) // past the link's release grace: disconnected
        r.cam.fake.armed = true
        r.cam.manager.want(Want.UI)
        advanceTimeBy(5_000)
        assertEquals(CameraJob.Stage.READY, r.job?.stage)
        assertNull(r.job?.code)
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun aCameraWithoutTheArmedFieldThatRefusesNotArmedKeepsThePackage() = runTest {
        val r = Rig(this)
        r.cam.fake.armed = false
        r.cam.fake.reportsArmed = false
        r.connect()
        assertNull(r.updates.progress.value.cameraStatus?.armed)
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.DOWNLOADED, r.job?.stage, "not FAILED: it can go after the setup")
        assertEquals("not_armed", r.job?.code)
        assertEquals(0, r.cam.fake.updateReceivedBytes(r.sha))
        assertEquals(Updates.SETUP_TITLE, UpdateCards.home(r.updates.record.value, r.updates.progress.value)?.title)
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun noReleasesMeansNothingToDo() = runTest {
        val r = Rig(this)
        r.gh.latestStatus = 404
        r.connect()
        assertEquals(Updates.RunResult.DONE, r.updates.run(CheckPolicy.Trigger.SCHEDULED))
        assertEquals(UpdateRecord.Outcome.NO_RELEASES, r.updates.record.value.lastOutcome)
        assertNull(r.job)
        assertNull(UpdateCards.home(r.updates.record.value, r.updates.progress.value))
        assertTrue(r.notifier.calls.isEmpty())
        r.cam.manager.release(Want.UI)
    }

    @Test
    fun downloadsWaitForWifiUnlessMobileDataIsAllowed() = runTest {
        val r = Rig(this)
        r.net = NetInfo(Net.METERED, dataSaverOn = false)
        r.connect()
        assertEquals(Updates.RunResult.WAIT_NETWORK, r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true))
        assertEquals(CameraJob.Stage.DOWNLOADING, r.job?.stage)
        assertTrue(r.gh.opens.isEmpty())
        assertEquals(1, r.needsNetwork)
        assertEquals("Waiting for Wi-Fi", r.updates.progress.value.waiting)
        r.net = NetInfo(Net.METERED, dataSaverOn = true)
        r.updates.setAllowMobileData(true)
        runCurrent()
        assertTrue(r.gh.opens.isEmpty(), "Data Saver still holds it")
        r.net = NetInfo(Net.METERED, dataSaverOn = false)
        r.updates.setAllowMobileData(true)
        advanceTimeBy(3_000)
        assertEquals(CameraJob.Stage.READY, r.job?.stage)
        r.cam.manager.release(Want.UI)
    }

    // ---------------- the app ----------------

    @Test
    fun appUpdateIsVerifiedAndInstalledWhenNobodyUsesTheApp() = runTest {
        val r = Rig(this, withApk = true, withPkg = false)
        r.updates.run(CheckPolicy.Trigger.SCHEDULED)
        assertEquals(listOf("dtt.a800s" to apk.size.toLong()), r.app.installed)
        assertEquals(AppJob.Stage.INSTALLING, r.updates.record.value.apps.single().stage)
        r.updates.onAppInstallResult("dtt.a800s", AppInstallResult.Success)
        assertTrue(r.updates.record.value.apps.isEmpty())
        assertTrue(r.dir.listFiles()!!.none { it.name.endsWith(".apk") })
    }

    @Test
    fun anApkWithTheWrongCertificateIsRefused() = runTest {
        val r = Rig(this, withApk = true, withPkg = false)
        r.app.facts = { CertCheck.ApkFacts("dtt.a800s", 10200, listOf("a".repeat(64), FakeGitHub.CERT_RELEASE), false) }
        r.updates.run(CheckPolicy.Trigger.SCHEDULED)
        assertTrue(r.app.installed.isEmpty())
        val job = r.updates.record.value.apps.single()
        assertEquals(AppJob.Stage.FAILED, job.stage)
        assertTrue(r.notifier.calls.single().startsWith("app failed"))
        assertTrue(r.dir.listFiles()!!.none { it.name.endsWith(".apk") }, "the refused APK is deleted")
        // A release cert other than the one release.json names is refused too.
        r.app.facts = { CertCheck.ApkFacts("dtt.a800s", 10200, listOf(FakeGitHub.CERT_DEBUG, "b".repeat(64)), false) }
        advanceTimeBy(61_000)
        r.updates.run(CheckPolicy.Trigger.MANUAL)
        assertEquals(2, r.notifier.calls.count { it.startsWith("app failed") }, "downloaded again, refused again")
        assertTrue(r.app.installed.isEmpty())
    }

    @Test
    fun installUnknownAppsMustBeAllowedFirst() = runTest {
        val r = Rig(this, withApk = true, withPkg = false)
        r.app.allowed = false
        r.updates.run(CheckPolicy.Trigger.SCHEDULED)
        assertEquals(AppJob.Stage.NEEDS_PERMISSION, r.updates.record.value.apps.single().stage)
        assertEquals(listOf("permission"), r.notifier.calls)
        r.app.allowed = true
        r.updates.installApps()
        runCurrent()
        assertEquals(1, r.app.installed.size)
    }

    @Test
    fun theAppIsNotReplacedWhileInUse() = runTest {
        val r = Rig(this, withApk = true, withPkg = false)
        r.app.onScreen = true
        r.updates.run(CheckPolicy.Trigger.SCHEDULED)
        assertEquals(AppJob.Stage.READY, r.updates.record.value.apps.single().stage)
        assertTrue(r.app.installed.isEmpty())
        r.updates.installApps() // the user's tap
        runCurrent()
        assertEquals(1, r.app.installed.size)
        // Android asks the user (first install by this app): the notification carries the question.
        r.updates.onAppInstallResult("dtt.a800s", AppInstallResult.NeedsUser(null))
        assertEquals(AppJob.Stage.NEEDS_USER, r.updates.record.value.apps.single().stage)
        assertEquals("confirm 1.2.0", r.notifier.calls.last())
        r.updates.onAppInstallResult("dtt.a800s", AppInstallResult.Failed(Updates.STATUS_ABORTED, "user said no"))
        assertEquals(AppJob.Stage.READY, r.updates.record.value.apps.single().stage)
        // The new version starts: MY_PACKAGE_REPLACED clears the job.
        r.updates.onReplaced("dtt.a800s", 10200)
        assertTrue(r.updates.record.value.apps.isEmpty())
    }

    @Test
    fun installAsksAgainAfterAndroidsQuestionWasSwipedAway() = runTest {
        val r = Rig(this, withApk = true, withPkg = false)
        r.updates.run(CheckPolicy.Trigger.SCHEDULED)
        r.updates.onAppInstallResult("dtt.a800s", AppInstallResult.NeedsUser(null))
        assertEquals("confirm 1.2.0", r.notifier.app)
        // The next checks find the same release: the question stays up and is not opened again.
        advanceTimeBy(61_000)
        r.updates.run(CheckPolicy.Trigger.MANUAL, userInitiated = true)
        r.updates.setAllowMobileData(true)
        runCurrent()
        assertEquals(AppJob.Stage.NEEDS_USER, r.updates.record.value.apps.single().stage)
        assertEquals("confirm 1.2.0", r.notifier.app, "still there to tap")
        assertEquals(1, r.app.installed.size)
        // Swiped away: the Install button starts a new session.
        r.updates.installApps()
        runCurrent()
        assertEquals(2, r.app.installed.size)
        assertEquals(AppJob.Stage.INSTALLING, r.updates.record.value.apps.single().stage)
        // The release was withdrawn for an older one: nothing waits any more, so nothing asks.
        r.updates.onAppInstallResult("dtt.a800s", AppInstallResult.NeedsUser(null))
        r.gh.releaseJson = FakeGitHub.releaseJson(apk, null, versionCode = 1)
        r.gh.latestHeaders = mapOf("etag" to "\"another\"")
        advanceTimeBy(61_000)
        r.updates.run(CheckPolicy.Trigger.MANUAL)
        assertTrue(r.updates.record.value.apps.isEmpty())
        assertNull(r.notifier.app)
    }

    @Test
    fun anInstallCutOffByTheEndOfTheProcessIsReadyAgainAtStart() = runTest {
        val first = Rig(this, withApk = true, withPkg = false)
        first.updates.run(CheckPolicy.Trigger.SCHEDULED)
        assertEquals(AppJob.Stage.INSTALLING, first.store.load().apps.single().stage)
        // Killed while it copied the APK: no outcome will ever come, although Android keeps the
        // session it had open active until the phone restarts.
        val next = Rig(this, withApk = true, withPkg = false, store = first.store, dir = first.dir)
        next.app.sessions += InstallSession(7, sealed = false, active = true)
        next.updates.start()
        assertEquals(AppJob.Stage.READY, next.updates.record.value.apps.single().stage)
        assertTrue(next.app.sessions.isEmpty(), "the session cut off is abandoned")
        next.updates.installApps()
        runCurrent()
        assertEquals(1, next.app.installed.size)
    }

    @Test
    fun aCommittedInstallOutlivesTheProcess() = runTest {
        // Nothing committed: ready. Being installed: left alone. Waiting for the user: Install
        // asks again. The session cut off beside it goes each time.
        val cutOff = InstallSession(7, sealed = false, active = true)
        for ((session, want) in listOf(
            null to AppJob.Stage.READY,
            InstallSession(8, sealed = true, active = true) to AppJob.Stage.INSTALLING,
            InstallSession(8, sealed = true, active = false) to AppJob.Stage.NEEDS_USER,
        )) {
            val first = Rig(this, withApk = true, withPkg = false)
            first.updates.run(CheckPolicy.Trigger.SCHEDULED)
            val next = Rig(this, withApk = true, withPkg = false, store = first.store, dir = first.dir)
            next.app.sessions += listOfNotNull(cutOff, session)
            next.updates.start()
            assertEquals(want, next.updates.record.value.apps.single().stage)
            assertEquals(listOfNotNull(session), next.app.sessions, "a committed session is kept")
            if (want != AppJob.Stage.NEEDS_USER) continue
            // The broadcast that started this process still shows Android's question.
            next.updates.onAppInstallResult("dtt.a800s", AppInstallResult.NeedsUser(null))
            assertNotNull(next.notifier.app)
            next.updates.installApps()
            runCurrent()
            assertEquals(1, next.app.installed.size)
        }
    }

    @Test
    fun anOlderOrEqualApkIsIgnored() = runTest {
        val r = Rig(this, withApk = true, withPkg = false)
        r.gh.releaseJson = FakeGitHub.releaseJson(apk, null, versionCode = 1)
        r.updates.run(CheckPolicy.Trigger.SCHEDULED)
        assertTrue(r.updates.record.value.apps.isEmpty())
        assertTrue(r.gh.opens.isEmpty())
    }

    /** "Install now" restarts the camera: not from a locked phone. The JVM can't build a notification, so the source is checked. */
    @Test
    fun installNowOnTheNotificationNeedsTheUnlock() {
        val src = File("src/main/kotlin")
            .resolve("dtt/a800s/update/UpdateNotifications.kt").readText()
        val actions = Regex("addAction\\((\\w+)").findAll(src).map { it.groupValues[1] }.toList()
        assertEquals(listOf("installNow"), actions)
        assertTrue(Regex("val installNow = NotificationCompat\\.Action\\.Builder\\([^\n]*install\\)\\s*\\.setAuthenticationRequired\\(true\\)").containsMatchIn(src))
    }

    // ---------------- the install state machine ----------------

    @Test
    fun installStateMachine() {
        val c = CameraRelease("1.2.0", 42, 40, "p", "0".repeat(64), 1, "b5b793aaa3814bcc", "reboot", "https://x/p")
        val j = CameraJob(c, CameraJob.Stage.INSTALLING, fromVersion = "1.1.0", fromCounter = 41)
        fun st(state: UpdateState, counter: Int = 41, code: String? = null) = UpdateStatus(state, "v", counter, code = code)
        val t = 1_000L
        assertEquals(CameraJob.Stage.INSTALLING, CameraInstallMachine.next(j, st(UpdateState.VERIFIED), t).stage, "the camera hasn't moved yet")
        assertEquals(CameraJob.Stage.INSTALLING, CameraInstallMachine.next(j, st(UpdateState.IDLE), t).stage)
        val restarting = CameraInstallMachine.next(j, st(UpdateState.RESTARTING), t)
        assertEquals(CameraJob.Stage.RESTARTING, restarting.stage)
        assertEquals(CameraJob.Stage.RESTARTING, CameraInstallMachine.linkLost(j).stage, "the link drops with a reboot")
        val done = CameraInstallMachine.next(restarting, st(UpdateState.IDLE, 42), t)
        assertEquals(CameraJob.Stage.DONE, done.stage)
        assertEquals(t, done.doneAtMs)
        val late = CameraInstallMachine.next(done, st(UpdateState.IDLE, 41, "rolled_back"), t + 60_000)
        assertEquals(CameraJob.Stage.ROLLED_BACK, late.stage, "a fallback after the first boot still counts")
        assertEquals(CameraJob.Stage.DONE, CameraInstallMachine.next(done, st(UpdateState.IDLE, 41, "rolled_back"), t + CameraInstallMachine.ROLLBACK_WATCH_MS + 1).stage)
        assertEquals(CameraJob.Stage.ROLLED_BACK, CameraInstallMachine.next(restarting, st(UpdateState.IDLE, 41, "rolled_back"), t).stage)
        val failed = CameraInstallMachine.next(j, st(UpdateState.FAILED, code = "unhealthy"), t)
        assertEquals(CameraJob.Stage.FAILED to "unhealthy", failed.stage to failed.code)
        val noTake = CameraInstallMachine.next(restarting, st(UpdateState.IDLE, 41), t)
        assertEquals(CameraJob.Stage.FAILED to "not_installed", noTake.stage to noTake.code)
        val ready = j.copy(stage = CameraJob.Stage.READY)
        assertEquals(ready, CameraInstallMachine.next(ready, st(UpdateState.IDLE, 42), t), "nothing moves before the tap")
    }
}
