package dtt.a800s.update

import dtt.a800s.i18n.tr
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter

/** The Home card for updates: what to say, and the one action it offers. */
data class HomeUpdateCard(val title: String, val detail: String, val action: Action? = null) {
    enum class Action { INSTALL_CAMERA }
}

/** What the screens say about updates, from [UpdateRecord] and [UpdateProgress] (pure, unit-tested). */
object UpdateCards {
    private fun pct(f: Float) = "${(f * 100).toInt().coerceIn(0, 100)} %"

    fun home(r: UpdateRecord, p: UpdateProgress): HomeUpdateCard? {
        r.camera?.let { j -> camera(j, r, p)?.let { return it } }
        val app = r.apps.firstOrNull { it.stage in setOf(AppJob.Stage.NEEDS_PERMISSION, AppJob.Stage.NEEDS_USER) }
        if (app != null) return HomeUpdateCard(tr("App update {0} is ready", app.release.versionName), appLine(app, p))
        return null
    }

    private fun camera(j: CameraJob, r: UpdateRecord, p: UpdateProgress): HomeUpdateCard? {
        val v = j.release.version
        val tooOld = r.cameraCounter?.let { CameraUpdateRules.eligibility(it, j.release) as? CameraEligibility.TooOld }
        return when (j.stage) {
            CameraJob.Stage.DOWNLOADING -> null
            CameraJob.Stage.DOWNLOADED, CameraJob.Stage.UPLOADING ->
                if (tooOld != null) HomeUpdateCard(tr("DTT Dashcam {0} can't install over this camera's version", v), tr("Update the camera another way first"))
                else if (j.code == dtt.a800s.camera.ErrorCodes.NOT_ARMED) HomeUpdateCard(Updates.SETUP_TITLE, Updates.SETUP_WORDS)
                else HomeUpdateCard(tr("DTT Dashcam {0} is ready", v), cameraLine(j, r, p))
            CameraJob.Stage.READY -> HomeUpdateCard(UpdateWords.cameraReadyTitle(v), UpdateWords.installNote(j.release.scope), HomeUpdateCard.Action.INSTALL_CAMERA)
            CameraJob.Stage.INSTALLING -> HomeUpdateCard(tr("Installing DTT Dashcam {0}", v), tr("Keep the camera powered"))
            CameraJob.Stage.RESTARTING -> HomeUpdateCard(tr("The camera is restarting"), tr("DTT Dashcam {0} · about a minute without recording", v))
            else -> UpdateWords.cameraResult(j).let { (t, d) -> HomeUpdateCard(t, d) }
        }
    }

    /** The camera package's state in one line. */
    fun cameraLine(j: CameraJob, r: UpdateRecord, p: UpdateProgress): String = when (j.stage) {
        CameraJob.Stage.DOWNLOADING -> p.cameraDownload?.let { tr("Downloading · {0}", pct(it)) } ?: p.waiting ?: tr("Downloads on the next check")
        CameraJob.Stage.DOWNLOADED -> p.uploadBlocked?.let { tr("{0}: it goes to the camera after that", it) }
            ?: j.code?.let { Updates.uploadWords(it) } ?: tr("On the phone · goes to the camera when connected")
        CameraJob.Stage.UPLOADING -> p.cameraUpload?.let { tr("Sending to the camera · {0}", pct(it)) } ?: tr("Sending to the camera")
        CameraJob.Stage.READY -> UpdateWords.installNote(j.release.scope)
        CameraJob.Stage.INSTALLING -> tr("Installing · keep the camera powered")
        CameraJob.Stage.RESTARTING -> tr("The camera is restarting · waiting for it to come back")
        else -> UpdateWords.cameraResult(j).second
    }

    /** One APK's state in one line. */
    fun appLine(j: AppJob, p: UpdateProgress): String = when (j.stage) {
        AppJob.Stage.DOWNLOADING -> p.appDownload[j.release.packageName]?.let { tr("Downloading · {0}", pct(it)) } ?: p.waiting ?: tr("Downloads on the next check")
        AppJob.Stage.READY -> j.detail?.let { if (it == AppJob.CANCELLED) tr("Cancelled") else it }?.let { tr("{0} · tap Install", it) } ?: tr("Downloaded and checked · installs when you're not using the app")
        AppJob.Stage.NEEDS_PERMISSION -> tr("Allow \"Install unknown apps\" for this app to install it")
        AppJob.Stage.INSTALLING -> tr("Installing…")
        AppJob.Stage.NEEDS_USER -> tr("Android asks you to confirm: tap the notification or Install")
        AppJob.Stage.FAILED -> j.detail?.let { tr("Not installed: {0}", it) } ?: tr("Not installed: unknown reason")
    }

    /** "Checked 20 Dec, 10:42 · No releases yet" and the like. */
    fun checkLine(r: UpdateRecord, p: UpdateProgress, zone: ZoneId = ZoneId.systemDefault(), nowMs: Long = System.currentTimeMillis()): String {
        if (p.checking) return tr("Checking…")
        val fmt = DateTimeFormatter.ofPattern("d MMM, HH:mm")
        val whenText = r.lastCheckMs?.let { tr("Checked {0}", fmt.format(Instant.ofEpochMilli(it).atZone(zone))) } ?: tr("Not checked yet")
        val what = when (r.lastOutcome) {
            null -> null
            UpdateRecord.Outcome.NO_RELEASES -> tr("No releases yet")
            UpdateRecord.Outcome.FOUND -> r.index?.let { tr("Latest release {0}", it.tag) }
            UpdateRecord.Outcome.IGNORED -> r.ignoredReason?.let { tr("Latest release not usable by this app ({0})", it) } ?: tr("Latest release not usable by this app")
            UpdateRecord.Outcome.LIMITED -> r.notBeforeMs?.takeIf { it > nowMs }
                ?.let { tr("GitHub asked to wait until {0}", DateTimeFormatter.ofPattern("HH:mm").format(Instant.ofEpochMilli(it).atZone(zone))) }
                ?: tr("GitHub asked to wait")
            UpdateRecord.Outcome.FAILED -> r.index?.let { tr("Couldn't reach GitHub · last seen {0}", it.tag) } ?: tr("Couldn't reach GitHub")
        }
        return listOfNotNull(whenText, what).joinToString(" · ")
    }
}
