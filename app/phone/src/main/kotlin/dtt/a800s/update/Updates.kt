package dtt.a800s.update

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.Feature
import dtt.a800s.camera.UpdatePackage
import dtt.a800s.camera.UpdateStatus
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.LinkProgress
import dtt.a800s.connection.LinkTone
import dtt.a800s.diag.AppLog
import dtt.a800s.i18n.tr
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File

/** A package this app can update: itself, and the "A800S live" package when it is installed. */
data class AppTarget(val flavor: String, val packageName: String, val versionCode: Long, val versionName: String, val label: String)

/** How an install session ended ([AppInstallReceiver]). */
sealed interface AppInstallResult {
    data object Success : AppInstallResult
    /** Android wants the user's OK: [confirm] is the system's Intent. */
    data class NeedsUser(val confirm: Any?) : AppInstallResult
    data class Failed(val status: Int, val message: String?) : AppInstallResult
}

/**
 * A PackageInstaller session of ours. [sealed]: it was committed, so an outcome comes. [active]:
 * open or being installed. A session whose process died while it was open also stays active,
 * until the phone restarts. A committed one that waits for the user's OK is not active.
 */
data class InstallSession(val id: Int, val sealed: Boolean, val active: Boolean)

/** The Android side of app updates ([AndroidAppSide]); a fake in tests. */
interface AppSide {
    fun targets(): List<AppTarget>
    /** `getPackageArchiveInfo(…, GET_SIGNING_CERTIFICATES)` of a downloaded APK. */
    fun inspect(apk: File): CertCheck.ApkFacts?
    /** SHA-256 of [packageName]'s current signing certificate as installed. */
    fun installedCert(packageName: String): String?
    /** "Install unknown apps" allowed for this app (`canRequestPackageInstalls`). */
    fun canInstall(): Boolean
    /** The app is on screen: installing over it now would close it. */
    fun foreground(): Boolean
    /** Commits [apk] to a PackageInstaller session; the outcome comes to [Updates.onAppInstallResult]. */
    fun install(apk: File, release: AppRelease)
    /** Our PackageInstaller sessions for [packageName] that have not ended. */
    fun installSessions(packageName: String): List<InstallSession>
    /** Drops the session [id] and what was copied into it. */
    fun abandonSession(id: Int)
}

/** What the user is told outside the app ([UpdateNotifications]). */
interface UpdateNotifier {
    fun cameraReady(version: String, scope: String)
    fun cameraResult(job: CameraJob)
    fun cancelCamera()
    fun appNeedsPermission()
    fun appNeedsUser(label: String, versionName: String, confirm: Any?)
    fun appFailed(label: String, detail: String)
    fun cancelApp()
}

data class NetInfo(val net: Net, val dataSaverOn: Boolean)

/** What the screens show besides [UpdateRecord]: transfers under way and why things wait. */
data class UpdateProgress(
    val checking: Boolean = false,
    /** Package name → fraction of the APK on the phone. */
    val appDownload: Map<String, Float> = emptyMap(),
    val cameraDownload: Float? = null,
    val cameraUpload: Float? = null,
    /** Why large downloads wait (Wi-Fi, Data Saver). */
    val waiting: String? = null,
    /** Why the package does not go to the camera now. */
    val uploadBlocked: String? = null,
    /** The camera's update status when last read (API §11). */
    val cameraStatus: UpdateStatus? = null,
    /** The last thing that went wrong, in words. */
    val message: String? = null,
    /** [message] is [Updates.SETUP_WORDS]: it goes once the camera takes the package. */
    val needsSetup: Boolean = false,
    /** Release entries that were dropped, or why a check did not run. */
    val note: String? = null,
)

/**
 * App and camera updates from GitHub Releases (app/README.md "Updates").
 *
 * - [run]: check `releases/latest` (WorkManager daily, at app start at most every 6 h, Check now),
 *   then download what is newer (unmetered by default), verify, and install the app.
 * - [start]: while the camera is connected, upload a downloaded camera package (not during an
 *   event clip or a clip download), then ask; [installCamera] only after the user's tap; follow
 *   the install to done, rolled back or failed.
 */
class Updates(
    private val http: UpdateHttp,
    private val store: UpdateStore,
    private val dir: File,
    private val appSide: AppSide,
    private val repo: CameraRepository,
    private val session: CameraSession,
    private val linkProgress: LinkProgress,
    private val clipDownloads: StateFlow<Int>,
    private val notifier: UpdateNotifier,
    private val netInfo: () -> NetInfo,
    private val scope: CoroutineScope,
    private val clock: () -> Long,
    slug: String,
    io: CoroutineDispatcher = Dispatchers.IO,
    /** The navigation add-on is going to the camera, which holds one package at a time: the update waits. */
    private val addonBusy: Flow<Boolean> = flowOf(false),
) {
    private val checker = ReleaseChecker(http, slug, clock)
    private val fetcher = PackageFetcher(http, io)
    private val _record = MutableStateFlow(store.load())
    val record: StateFlow<UpdateRecord> = _record.asStateFlow()
    private val _progress = MutableStateFlow(UpdateProgress())
    val progress: StateFlow<UpdateProgress> = _progress.asStateFlow()
    private val runLock = Mutex()
    private var uploadJob: Job? = null
    private var started = false

    /** Called when a download waits for a network the policy allows (DttApp schedules [UpdateWorker]). */
    var onNeedsNetwork: ((NetInfo, Boolean) -> Unit)? = null

    enum class RunResult { DONE, RETRY, WAIT_NETWORK }

    private fun edit(f: (UpdateRecord) -> UpdateRecord): UpdateRecord = synchronized(_record) {
        val r = f(_record.value)
        if (r != _record.value) { _record.value = r; runCatching { store.save(r) }.onFailure { AppLog.w(TAG, "state not saved", it) } }
        r
    }

    private fun editCamera(f: (CameraJob) -> CameraJob) = edit { r -> r.camera?.let { r.copy(camera = f(it)) } ?: r }
    private fun editApp(pkg: String, f: (AppJob) -> AppJob?) = edit { r -> r.copy(apps = r.apps.mapNotNull { if (it.release.packageName == pkg) f(it) else it }) }

    // ---------------- check and download ----------------

    fun checkNow() {
        scope.launch { run(CheckPolicy.Trigger.MANUAL, userInitiated = true) }
    }

    fun setAllowMobileData(on: Boolean) {
        edit { it.copy(allowMobileData = on) }
        scope.launch { download(userInitiated = true) }
    }

    /** A check (unless [CheckPolicy] says not now), then the downloads, then the app install when nobody is using the app. */
    suspend fun run(trigger: CheckPolicy.Trigger, userInitiated: Boolean = false): RunResult = runLock.withLock {
        _progress.update { it.copy(checking = true, message = null, needsSetup = false) }
        val before = _record.value
        val (after, note) = try { checker.check(before, trigger) } finally { _progress.update { it.copy(checking = false) } }
        val skipped = after === before && note != null
        edit { cur -> cur.copy(etag = after.etag, lastCheckMs = after.lastCheckMs, lastOutcome = after.lastOutcome, notBeforeMs = after.notBeforeMs,
            failures = after.failures, index = after.index, ignoredReason = after.ignoredReason) }
        _progress.update { it.copy(note = note?.let { n -> if (skipped) tr("Not checked: {0}", n) else tr("Left out of the release: {0}", n) }) }
        if (!skipped) {
            if (after.lastOutcome == UpdateRecord.Outcome.FAILED) AppLog.i(TAG, "check failed: ${checker.lastFailure}")
            reconcile()
        }
        val d = download(userInitiated)
        when {
            d == RunResult.WAIT_NETWORK -> d
            !skipped && after.lastOutcome == UpdateRecord.Outcome.FAILED && trigger != CheckPolicy.Trigger.MANUAL -> RunResult.RETRY
            else -> d
        }
    }

    /** Jobs follow the latest release: new ones for newer packages, old ones and their files dropped. */
    private fun reconcile() {
        val r = _record.value
        // No usable release now (404, ignored): what was already found stays, so a package staged
        // on the camera can still be installed.
        val index = r.index ?: return
        val targets = appSide.targets()
        val apps = targets.mapNotNull { t ->
            val existing = r.apps.firstOrNull { it.release.packageName == t.packageName }
            val pick = AppUpdateRules.pick(index, t.flavor, t.packageName, t.versionCode)
            when {
                existing != null && existing.stage == AppJob.Stage.INSTALLING -> existing
                pick == null -> null
                existing != null && existing.release.sha256 == pick.sha256 && existing.stage != AppJob.Stage.FAILED -> existing
                else -> AppJob(pick, AppJob.Stage.DOWNLOADING)
            }
        }
        val cam = index.camera
        val job = r.camera
        val paired = session.paired.value != null
        val camera = when {
            job != null && job.installing -> job
            !paired -> job?.takeIf { it.stage in RESULT_STAGES }
            cam == null -> job
            job != null && job.release.sha256 == cam.sha256 -> job
            r.cameraCounter != null && CameraUpdateRules.eligibility(r.cameraCounter, cam) !is CameraEligibility.Eligible -> job?.takeIf { it.stage in RESULT_STAGES }
            else -> CameraJob(cam, CameraJob.Stage.DOWNLOADING)
        }
        edit { it.copy(apps = apps, camera = camera) }
        // The notification carries Android's question: it goes only when no job waits for the user.
        if (apps.none { it.stage == AppJob.Stage.NEEDS_USER || it.stage == AppJob.Stage.NEEDS_PERMISSION }) notifier.cancelApp()
        tidyFiles()
    }

    private fun appFile(a: AppRelease) = File(dir, "app-${a.packageName}-${a.versionCode}.apk")
    private fun cameraFile(c: CameraRelease) = File(dir, "camera-${c.sha256.take(16)}.dttpkg")

    /** Removes downloads (and partial files) no job needs. */
    private fun tidyFiles() {
        val r = _record.value
        val keep = buildSet {
            r.apps.forEach { add(appFile(it.release).name) }
            r.camera?.takeIf { it.stage !in RESULT_STAGES }?.let { add(cameraFile(it.release).name) }
        }
        dir.listFiles()?.forEach { f ->
            val base = f.name.removePrefix(".").removeSuffix(".etag").removeSuffix(".part")
            if (base != "state.json" && !base.startsWith("state.json") && base !in keep) f.delete()
        }
    }

    private val downloadLock = Mutex()

    /** Downloads what the jobs need, if the network policy allows. One at a time (worker, Check now). */
    suspend fun download(userInitiated: Boolean): RunResult = downloadLock.withLock { downloadLocked(userInitiated) }

    private suspend fun downloadLocked(userInitiated: Boolean): RunResult {
        val r = _record.value
        val needsApp = r.apps.filter { it.stage == AppJob.Stage.DOWNLOADING }
        val needsCamera = r.camera?.takeIf { it.stage == CameraJob.Stage.DOWNLOADING }
        if (needsApp.isEmpty() && needsCamera == null) {
            _progress.update { it.copy(waiting = null) }
            maybeInstallApps(userInitiated)
            return RunResult.DONE
        }
        val net = netInfo()
        when (val d = DownloadPolicy.decide(net.net, r.allowMobileData, net.dataSaverOn)) {
            is DownloadPolicy.Decision.Wait -> {
                _progress.update { it.copy(waiting = d.reason) }
                onNeedsNetwork?.invoke(net, r.allowMobileData)
                return RunResult.WAIT_NETWORK
            }
            DownloadPolicy.Decision.Go -> _progress.update { it.copy(waiting = null) }
        }
        var retry = false
        for (job in needsApp) {
            val a = job.release
            val out = fetcher.fetch(a.url, appFile(a), a.size, a.sha256) { b -> _progress.update { it.copy(appDownload = it.appDownload + (a.packageName to b.toFloat() / a.size)) } }
            _progress.update { it.copy(appDownload = it.appDownload - a.packageName) }
            when (out) {
                is PackageFetcher.Outcome.Done -> verifyApp(a, out.file)
                is PackageFetcher.Outcome.Failed -> { retry = retry || out.retry; say(tr("App download stopped ({0})", out.code)) }
            }
        }
        if (needsCamera != null) {
            val c = needsCamera.release
            val out = fetcher.fetch(c.url, cameraFile(c), c.size, c.sha256) { b -> _progress.update { it.copy(cameraDownload = b.toFloat() / c.size) } }
            _progress.update { it.copy(cameraDownload = null) }
            when (out) {
                is PackageFetcher.Outcome.Done -> {
                    editCamera { j -> if (j.release.sha256 == c.sha256 && j.stage == CameraJob.Stage.DOWNLOADING) j.copy(stage = CameraJob.Stage.DOWNLOADED) else j }
                    scope.launch { maybeUpload() }
                }
                is PackageFetcher.Outcome.Failed -> { retry = retry || out.retry; say(tr("Camera update download stopped ({0})", out.code)) }
            }
        }
        maybeInstallApps(userInitiated)
        return if (retry) RunResult.RETRY else RunResult.DONE
    }

    // ---------------- the app ----------------

    private fun verifyApp(a: AppRelease, file: File) {
        when (val c = CertCheck.check(appSide.inspect(file), appSide.installedCert(a.packageName), a)) {
            CertCheck.Result.Ok -> editApp(a.packageName) { it.copy(stage = AppJob.Stage.READY, detail = null) }
            is CertCheck.Result.Refused -> {
                AppLog.w(TAG, "refused ${a.asset}: ${c.reason}")
                file.delete()
                editApp(a.packageName) { it.copy(stage = AppJob.Stage.FAILED, detail = c.reason) }
                notifier.appFailed(label(a), c.reason)
            }
        }
    }

    private fun label(a: AppRelease) = appSide.targets().firstOrNull { it.packageName == a.packageName }?.label ?: a.packageName

    /** True while installing over the app would interrupt someone: on screen, or the camera link up. */
    private fun busy(): Boolean = appSide.foreground() ||
        session.connection.value.let { it is ConnectionState.Connected || it is ConnectionState.Connecting }

    /**
     * Installs ready APKs: on the user's tap, or in the background when nobody is using the app
     * (an update closes the app, and with it the camera link). One that waits for Android's
     * question is started again only by [askAgain], the Install button: Android's dialog or its
     * notification may be gone, and a check must not open it by itself.
     */
    private fun maybeInstallApps(userInitiated: Boolean, askAgain: Boolean = false) {
        val ready = _record.value.apps.filter {
            it.stage == AppJob.Stage.READY || it.stage == AppJob.Stage.NEEDS_PERMISSION || (askAgain && it.stage == AppJob.Stage.NEEDS_USER)
        }
        if (ready.isEmpty()) return
        if (!appSide.canInstall()) {
            ready.forEach { j -> editApp(j.release.packageName) { it.copy(stage = AppJob.Stage.NEEDS_PERMISSION, notified = true) } }
            if (ready.any { !it.notified || it.stage != AppJob.Stage.NEEDS_PERMISSION }) notifier.appNeedsPermission()
            return
        }
        if (!userInitiated && busy()) {
            ready.forEach { j -> editApp(j.release.packageName) { it.copy(stage = AppJob.Stage.READY) } }
            return
        }
        // The other package first: installing this app ends this process.
        val own = appSide.targets().firstOrNull()?.packageName
        for (j in ready.sortedBy { it.release.packageName == own }) {
            val f = appFile(j.release)
            if (!f.isFile) { editApp(j.release.packageName) { it.copy(stage = AppJob.Stage.DOWNLOADING) }; continue }
            editApp(j.release.packageName) { it.copy(stage = AppJob.Stage.INSTALLING, detail = null) }
            try {
                appSide.install(f, j.release)
            } catch (e: Exception) {
                if (e is CancellationException) throw e
                AppLog.w(TAG, "install session failed", e)
                editApp(j.release.packageName) { it.copy(stage = AppJob.Stage.READY, detail = tr("Couldn't start the install ({0})", e.javaClass.simpleName)) }
            }
        }
    }

    /** "Install" on the Update screen. */
    fun installApps() {
        scope.launch { runLock.withLock { maybeInstallApps(userInitiated = true, askAgain = true) } }
    }

    fun onAppInstallResult(packageName: String, result: AppInstallResult) {
        val job = _record.value.apps.firstOrNull { it.release.packageName == packageName } ?: return
        when (result) {
            AppInstallResult.Success -> {
                editApp(packageName) { null }
                appFile(job.release).delete()
                tidyFiles()
            }
            is AppInstallResult.NeedsUser -> {
                editApp(packageName) { it.copy(stage = AppJob.Stage.NEEDS_USER, notified = true) }
                notifier.appNeedsUser(label(job.release), job.release.versionName, result.confirm)
            }
            is AppInstallResult.Failed -> {
                val detail = result.message?.takeIf { it.isNotBlank() } ?: "status ${result.status}"
                // Aborted by the user: ready again, installed on the next tap or quiet moment.
                val stage = if (result.status == STATUS_ABORTED) AppJob.Stage.READY else AppJob.Stage.FAILED
                editApp(packageName) { it.copy(stage = stage, detail = if (stage == AppJob.Stage.READY) AppJob.CANCELLED else detail) }
                if (stage == AppJob.Stage.FAILED) notifier.appFailed(label(job.release), detail)
            }
        }
    }

    /**
     * At start: INSTALLING is stored before the APK is copied into a session, so a process that
     * died meanwhile never gets an outcome, and the job would stay INSTALLING and hold back every
     * later release. Nobody can still be writing a session that was not committed, active or not:
     * it is abandoned and the job is ready again. A committed one is kept, as its outcome comes:
     * it is being installed, or Android waits for the user's OK (Install asks again).
     */
    private fun resumeAppInstalls() {
        for (j in _record.value.apps.filter { it.stage == AppJob.Stage.INSTALLING }) {
            val pkg = j.release.packageName
            val (committed, cutOff) = appSide.installSessions(pkg).partition { it.sealed }
            cutOff.forEach { appSide.abandonSession(it.id) }
            val stage = when {
                committed.any { it.active } -> AppJob.Stage.INSTALLING
                committed.isNotEmpty() -> AppJob.Stage.NEEDS_USER
                else -> AppJob.Stage.READY
            }
            editApp(pkg) { it.copy(stage = stage) }
        }
    }

    /** This app was replaced (`MY_PACKAGE_REPLACED`): the job for [versionCode] or older is done. */
    fun onReplaced(packageName: String, versionCode: Long) {
        val job = _record.value.apps.firstOrNull { it.release.packageName == packageName } ?: return
        if (job.release.versionCode <= versionCode) onAppInstallResult(packageName, AppInstallResult.Success)
    }

    // ---------------- the camera ----------------

    fun start() {
        if (started) return
        started = true
        resumeAppInstalls()
        scope.launch {
            var wasConnected = false
            session.connection.collect { c ->
                if (c is ConnectionState.Connected) { wasConnected = true; onConnected() }
                else if (wasConnected) {
                    wasConnected = false
                    uploadJob?.cancel()
                    editCamera { CameraInstallMachine.linkLost(it) }
                }
            }
        }
        // Install progress: each change the camera reports (state section or event) re-reads the status.
        scope.launch {
            session.state.map { it?.update }.distinctUntilChanged().collect { if (it != null && followingInstall()) readStatus() }
        }
        scope.launch {
            session.events.filterIsInstance<CameraEvent.Update>().collect { if (followingInstall()) readStatus() }
        }
        // No upload while an event clip is written or clips are being saved; resume when that ends.
        scope.launch {
            combine(session.state, clipDownloads, addonBusy) { s, n, addon ->
                CameraUpdateRules.uploadBlocked(s, n) ?: tr("Navigation is going to the camera").takeIf { addon }
            }.distinctUntilChanged().collect { why ->
                _progress.update { it.copy(uploadBlocked = why) }
                if (why != null) uploadJob?.cancel() else maybeUpload()
            }
        }
    }

    /** A camera package is being sent or installed. */
    val sendingToCamera: Boolean get() = _record.value.camera?.let { it.installing || it.stage == CameraJob.Stage.UPLOADING } == true

    private fun followingInstall(): Boolean = _record.value.camera?.let { it.installing || it.stage == CameraJob.Stage.DONE } == true

    private suspend fun onConnected() {
        if (Feature.UPDATE !in session.features.value) return
        readStatus() ?: return
        maybeUpload(fresh = true)
    }

    /** Reads `GET /update`, remembers the camera's version and counter, and moves the install on. */
    private suspend fun readStatus(): UpdateStatus? {
        val st = try { repo.updateStatus() } catch (e: CameraApiException) { return null }
        _progress.update { it.copy(cameraStatus = st) }
        if (st.currentCounter > 0 || st.currentVersion.isNotEmpty()) edit { it.copy(cameraVersion = st.currentVersion.ifEmpty { it.cameraVersion }, cameraCounter = st.currentCounter) }
        val before = _record.value.camera ?: return st
        val after = CameraInstallMachine.next(before, st, clock())
        if (after != before) {
            editCamera { after }
            if (after.stage != before.stage && after.stage in RESULT_STAGES) {
                notifier.cameraResult(after)
                tidyFiles()
            }
        }
        return st
    }

    private val uploadGate = Mutex()

    /**
     * Starts the upload when everything allows it. [fresh]: the camera's status was just read (on
     * connect), so a READY package the camera no longer holds can be sent again.
     */
    private suspend fun maybeUpload(fresh: Boolean = false): Unit = uploadGate.withLock {
        val job = _record.value.camera ?: return
        if (job.stage != CameraJob.Stage.DOWNLOADED && job.stage != CameraJob.Stage.UPLOADING && job.stage != CameraJob.Stage.READY) return
        if (job.stage == CameraJob.Stage.READY && !fresh) return
        if (session.connection.value !is ConnectionState.Connected || Feature.UPDATE !in session.features.value) return
        if (uploadJob?.isActive == true) return
        val st = _progress.value.cameraStatus ?: return
        when (CameraUpdateRules.eligibility(st.currentCounter, job.release)) {
            CameraEligibility.UpToDate -> { edit { it.copy(camera = null) }; notifier.cancelCamera(); tidyFiles(); return }
            is CameraEligibility.TooOld -> return
            CameraEligibility.Eligible -> Unit
        }
        val c = job.release
        // Already staged and checked on the camera (a phone restart after the upload, or another phone).
        if (st.state == dtt.a800s.camera.UpdateState.VERIFIED && st.stagedSha256.equals(c.sha256, ignoreCase = true)) { ready(); return }
        // No A/B boot script on the camera yet (API §11 `armed`): it would refuse the package, so
        // nothing is sent. The package stays on the phone and goes after the card setup.
        if (st.armed == false) { needsSetup(); return }
        if (job.stage == CameraJob.Stage.READY) {
            // The camera no longer holds it (restarted, or another package replaced it): send it again.
            editCamera { it.copy(stage = CameraJob.Stage.DOWNLOADED, notified = false) }
            notifier.cancelCamera()
        }
        if (_progress.value.uploadBlocked != null) return
        val file = cameraFile(c)
        if (!file.isFile || file.length() != c.size) { editCamera { it.copy(stage = CameraJob.Stage.DOWNLOADING) }; return }
        val pkg = UpdatePackage(c.version, c.sha256, c.size, c.counter, c.releaseKeyId, signatureValid = true, restart = c.scope,
            bytes = { file.inputStream() }, minCounter = c.minCounter, file = file)
        uploadJob = scope.launch {
            editCamera { it.copy(stage = CameraJob.Stage.UPLOADING, code = null) }
            _progress.update { if (it.needsSetup) it.copy(message = null, needsSetup = false) else it }
            try {
                repo.uploadUpdate(pkg).collect { p ->
                    val f = p.bytes.toFloat() / (p.totalBytes ?: c.size).coerceAtLeast(1)
                    _progress.update { it.copy(cameraUpload = f) }
                    linkProgress.put(LinkProgress.Segment(SEGMENT, tr("Camera update"), (f * 100).toInt(), LinkTone.INFO))
                }
                readStatus()
                ready()
            } catch (e: CancellationException) {
                editCamera { if (it.stage == CameraJob.Stage.UPLOADING) it.copy(stage = CameraJob.Stage.DOWNLOADED) else it }
                throw e
            } catch (e: CameraApiException) {
                uploadFailed(e)
            } finally {
                _progress.update { it.copy(cameraUpload = null) }
                linkProgress.remove(SEGMENT)
            }
        }
    }

    private fun ready() {
        val before = _record.value.camera ?: return
        editCamera { it.copy(stage = CameraJob.Stage.READY, code = null, notified = true) }
        if (!before.notified || before.stage != CameraJob.Stage.READY) notifier.cameraReady(before.release.version, before.release.scope)
    }

    private fun say(message: String) = _progress.update { it.copy(message = message, needsSetup = false) }

    /** The camera answered `not_armed`: say what to do, keep the package for after the card setup. */
    private fun needsSetup() {
        editCamera { if (it.stage == CameraJob.Stage.READY || it.stage == CameraJob.Stage.UPLOADING) it.copy(stage = CameraJob.Stage.DOWNLOADED, code = ErrorCodes.NOT_ARMED) else it.copy(code = ErrorCodes.NOT_ARMED) }
        _progress.update { it.copy(message = uploadWords(ErrorCodes.NOT_ARMED), needsSetup = true) }
    }

    private fun uploadFailed(e: CameraApiException) {
        when (e.code) {
            ErrorCodes.NOT_ARMED -> needsSetup()
            // The camera refused the package: no point sending it again.
            "bad_hash", "bad_signature", "rollback", "wrong_product", "bad_manifest", "delta_base", "refused" -> {
                editCamera { it.copy(stage = CameraJob.Stage.FAILED, code = e.code) }
                _record.value.camera?.let { notifier.cameraResult(it) }
                tidyFiles()
            }
            else -> {
                // Link lost, heat, no SD card, no space, busy: try again on the next connection.
                editCamera { it.copy(stage = CameraJob.Stage.DOWNLOADED, code = e.code) }
                say(uploadWords(e.code))
            }
        }
    }

    /** "Install now" (Update screen, Home card): the user's tap; the app on screen holds the link. */
    fun installCamera() = installCameraWhenConnected(connect = {})

    /**
     * "Install now" in the notification: the link may be down. [connect] starts it (the camera
     * service); the install waits for it up to [waitMs].
     */
    fun installCameraWhenConnected(connect: () -> Unit, waitMs: Long = 90_000) {
        scope.launch {
            if (session.connection.value !is ConnectionState.Connected) {
                connect()
                val ok = withTimeoutOrNull(waitMs) { session.connection.first { it is ConnectionState.Connected } } != null
                if (!ok) { say(tr("The camera isn't in range: install it when connected")); return@launch }
                readStatus()
            }
            installCameraNow()
        }
    }

    private suspend fun installCameraNow() {
        val job = _record.value.camera?.takeIf { it.stage == CameraJob.Stage.READY } ?: return
        val st = _progress.value.cameraStatus
        try {
            repo.installUpdate(job.release.sha256)
            editCamera { it.copy(stage = CameraJob.Stage.INSTALLING, code = null, fromVersion = st?.currentVersion, fromCounter = st?.currentCounter) }
            notifier.cancelCamera()
            readStatus()
        } catch (e: CameraApiException) {
            when (e.code) {
                ErrorCodes.BUSY -> say(tr("The camera is saving an event clip. Try again in a minute."))
                ErrorCodes.NOT_ARMED -> needsSetup()
                ErrorCodes.INVALID_VALUE, ErrorCodes.NOT_FOUND -> {
                    // Nothing verified on the camera any more: send it again.
                    editCamera { it.copy(stage = CameraJob.Stage.DOWNLOADED, notified = false) }
                    readStatus()
                    maybeUpload(fresh = true)
                }
                else -> say(tr("Install failed ({0})", e.code))
            }
        }
    }

    /** Clears a finished result (done, rolled back, failed) from the screens. */
    fun dismissCameraResult() {
        edit { r -> if (r.camera?.stage in RESULT_STAGES) r.copy(camera = null) else r }
        notifier.cancelCamera()
    }

    companion object {
        private const val TAG = "DttUpdates"
        const val SEGMENT = "camera-update"
        /** PackageInstaller.STATUS_FAILURE_ABORTED. */
        const val STATUS_ABORTED = 3
        val RESULT_STAGES = setOf(CameraJob.Stage.DONE, CameraJob.Stage.ROLLED_BACK, CameraJob.Stage.FAILED)
        val SETUP_TITLE: String get() = tr("Update this camera from the SD card")
        val SETUP_WORDS: String get() = tr("This camera can't take updates over Wi-Fi yet. Get the new version from the project's GitHub page and install it from the SD card, the same way as the first time.")

        fun uploadWords(code: String): String = when (code) {
            ErrorCodes.HEAT -> tr("The camera is too hot to take the update. It goes when it has cooled.")
            "sd_missing" -> tr("The camera has no SD card to stage the update on.")
            "no_space" -> tr("The camera has no room for the update, on its card or inside.")
            "updater_unavailable" -> tr("The camera's updater isn't answering. The update goes later.")
            ErrorCodes.BUSY -> tr("The camera is busy. The update goes later.")
            ErrorCodes.NOT_ARMED -> SETUP_WORDS
            else -> tr("Sending to the camera stopped ({0}). It carries on when connected.", code)
        }
    }
}
