package dtt.a800s.update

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
        if (app != null) return HomeUpdateCard("App update ${app.release.versionName} is ready", appLine(app, p))
        return null
    }

    private fun camera(j: CameraJob, r: UpdateRecord, p: UpdateProgress): HomeUpdateCard? {
        val v = j.release.version
        val tooOld = r.cameraCounter?.let { CameraUpdateRules.eligibility(it, j.release) as? CameraEligibility.TooOld }
        return when (j.stage) {
            CameraJob.Stage.DOWNLOADING -> null
            CameraJob.Stage.DOWNLOADED, CameraJob.Stage.UPLOADING ->
                if (tooOld != null) HomeUpdateCard("DTT Dashcam $v can't install over this camera's version", "Update the camera another way first")
                else if (j.code == dtt.a800s.camera.ErrorCodes.NOT_ARMED) HomeUpdateCard(Updates.SETUP_TITLE, Updates.SETUP_WORDS)
                else HomeUpdateCard("DTT Dashcam $v is ready", cameraLine(j, r, p))
            CameraJob.Stage.READY -> HomeUpdateCard(UpdateWords.cameraReadyTitle(v), UpdateWords.installNote(j.release.scope), HomeUpdateCard.Action.INSTALL_CAMERA)
            CameraJob.Stage.INSTALLING -> HomeUpdateCard("Installing DTT Dashcam $v", "Keep the camera powered")
            CameraJob.Stage.RESTARTING -> HomeUpdateCard("The camera is restarting", "DTT Dashcam $v · about a minute without recording")
            else -> UpdateWords.cameraResult(j).let { (t, d) -> HomeUpdateCard(t, d) }
        }
    }

    /** The camera package's state in one line. */
    fun cameraLine(j: CameraJob, r: UpdateRecord, p: UpdateProgress): String = when (j.stage) {
        CameraJob.Stage.DOWNLOADING -> p.cameraDownload?.let { "Downloading · ${pct(it)}" } ?: p.waiting ?: "Downloads on the next check"
        CameraJob.Stage.DOWNLOADED -> p.uploadBlocked?.let { "$it: it goes to the camera after that" }
            ?: j.code?.let { Updates.uploadWords(it) } ?: "On the phone · goes to the camera when connected"
        CameraJob.Stage.UPLOADING -> p.cameraUpload?.let { "Sending to the camera · ${pct(it)}" } ?: "Sending to the camera"
        CameraJob.Stage.READY -> UpdateWords.installNote(j.release.scope)
        CameraJob.Stage.INSTALLING -> "Installing · keep the camera powered"
        CameraJob.Stage.RESTARTING -> "The camera is restarting · waiting for it to come back"
        else -> UpdateWords.cameraResult(j).second
    }

    /** One APK's state in one line. */
    fun appLine(j: AppJob, p: UpdateProgress): String = when (j.stage) {
        AppJob.Stage.DOWNLOADING -> p.appDownload[j.release.packageName]?.let { "Downloading · ${pct(it)}" } ?: p.waiting ?: "Downloads on the next check"
        AppJob.Stage.READY -> j.detail?.let { "$it · tap Install" } ?: "Downloaded and checked · installs when you're not using the app"
        AppJob.Stage.NEEDS_PERMISSION -> "Allow \"Install unknown apps\" for this app to install it"
        AppJob.Stage.INSTALLING -> "Installing…"
        AppJob.Stage.NEEDS_USER -> "Android asks you to confirm: tap the notification or Install"
        AppJob.Stage.FAILED -> "Not installed: ${j.detail ?: "unknown reason"}"
    }

    /** "Checked 20 Dec, 10:42 · No releases yet" and the like. */
    fun checkLine(r: UpdateRecord, p: UpdateProgress, zone: ZoneId = ZoneId.systemDefault(), nowMs: Long = System.currentTimeMillis()): String {
        if (p.checking) return "Checking…"
        val fmt = DateTimeFormatter.ofPattern("d MMM, HH:mm")
        val whenText = r.lastCheckMs?.let { "Checked " + fmt.format(Instant.ofEpochMilli(it).atZone(zone)) } ?: "Not checked yet"
        val what = when (r.lastOutcome) {
            null -> null
            UpdateRecord.Outcome.NO_RELEASES -> "No releases yet"
            UpdateRecord.Outcome.FOUND -> r.index?.let { "Latest release ${it.tag}" }
            UpdateRecord.Outcome.IGNORED -> "Latest release not usable by this app" + (r.ignoredReason?.let { " ($it)" } ?: "")
            UpdateRecord.Outcome.LIMITED -> "GitHub asked to wait" + (r.notBeforeMs?.takeIf { it > nowMs }?.let { " until " + DateTimeFormatter.ofPattern("HH:mm").format(Instant.ofEpochMilli(it).atZone(zone)) } ?: "")
            UpdateRecord.Outcome.FAILED -> "Couldn't reach GitHub" + (r.index?.let { " · last seen ${it.tag}" } ?: "")
        }
        return listOfNotNull(whenText, what).joinToString(" · ")
    }
}
