package dtt.a800s.diag

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Process
import android.provider.MediaStore
import android.provider.Settings
import androidx.core.net.toUri
import dtt.a800s.BuildConfig
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.Feature
import dtt.a800s.camera.logic.DiagReport
import dtt.a800s.camera.logic.ProblemReport
import dtt.a800s.camera.logic.ReportKind
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import dtt.a800s.core.CoreRedaction
import dtt.a800s.data.Prefs
import dtt.a800s.ui.common.DeviceFiles
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import java.io.File
import java.time.Instant
import java.util.concurrent.TimeUnit

/** Where Report a problem gets its material and puts the zip ([ReportViewModel]). */
interface ReportSource {
    /** True when the camera is connected and offers its diagnostics bundle. */
    fun cameraReady(): Boolean

    /** Collects logs, versions and (if [withCamera]) the camera's bundle; raw, not yet redacted. */
    suspend fun collect(kind: ReportKind, title: String, description: String, steps: String, withCamera: Boolean): ProblemReport.Inputs

    /** The shared redaction rules, with the secrets this phone knows. */
    fun redaction(): DiagReport.Redaction

    /** Saves the zip to Downloads/DTT; returns where, for the user. */
    suspend fun saveToDownloads(report: ProblemReport.Report, name: String): String

    /** The share sheet with the zip. */
    suspend fun share(report: ProblemReport.Report, name: String): Intent

    fun openUrl(url: String)
}

/**
 * [ReportSource] on the phone: this app's [AppLog], the "A800S live" package's log through its
 * [LogProvider], this process's logcat, the last exit reasons, versions, and the camera's bundle
 * (`GET /api/v1/diagnostics`). Redaction is dtt-core's ([CoreRedaction]), with the hotspot name
 * and passphrase, the camera's name and id, the car's Bluetooth name and the phone's own name.
 */
class AndroidReportSource(
    private val context: Context,
    private val repository: CameraRepository,
    private val session: CameraSession,
    private val prefs: Prefs,
    private val files: DeviceFiles,
) : ReportSource {

    override fun cameraReady(): Boolean =
        session.connection.value is ConnectionState.Connected && Feature.DIAGNOSTICS in session.features.value

    override suspend fun collect(kind: ReportKind, title: String, description: String, steps: String, withCamera: Boolean): ProblemReport.Inputs {
        val notes = ArrayList<String>()
        val camera = if (!withCamera) {
            null
        } else if (!cameraReady()) {
            notes += if (session.connection.value is ConnectionState.Connected) "camera: its software has no diagnostics bundle" else "camera: not connected"
            null
        } else {
            try {
                withTimeout(CAMERA_TIMEOUT_MS) { repository.diagnostics(CAMERA_BOOTS) }
            } catch (e: CameraApiException) {
                notes += "camera: ${e.code}"
                AppLog.w(TAG, "camera bundle: ${e.code}")
                null
            } catch (_: TimeoutCancellationException) {
                notes += "camera: no answer in ${CAMERA_TIMEOUT_MS / 1000} s"
                null
            }
        }
        return withContext(Dispatchers.IO) {
            AppLog.i(TAG, "report: ${kind.wire}, camera ${if (camera != null) "${camera.size} bytes" else "none"}")
            val appLog = AppLog.files().joinToString("") { it.readText() }.ifEmpty { null }
            val live = if (context.packageName == LIVE_HOST) LogProvider.readLive(context) else null
            if (context.packageName == LIVE_HOST && live == null) notes += "live: no log (not installed, never run, or a different signature)"
            ProblemReport.Inputs(
                kind, title, description, steps,
                appLog = appLog,
                liveLog = live,
                logcat = logcat(),
                exits = ExitReasons.read(context, 10).joinToString("\n") {
                    "${Instant.ofEpochMilli(it.atMs)} ${ExitReasons.name(it.reason)} (reason ${it.reason}) ${it.description.orEmpty()} pss ${it.pssKb} kB ${it.processName.orEmpty()}".trim()
                }.ifEmpty { null },
                device = device(),
                camera = camera,
                notes = notes,
                at = Instant.now(),
                repo = BuildConfig.UPDATE_REPO,
            )
        }
    }

    override fun redaction(): DiagReport.Redaction {
        val secrets = ArrayList<String>()
        session.paired.value?.let { p -> secrets += listOf(p.ssid, p.passphrase, p.name, p.cameraId, p.bssid) }
        prefs.carDevice.value?.let { secrets += listOf(it.name, it.address) }
        runCatching { Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME) }.getOrNull()?.let { secrets += it }
        return CoreRedaction(secrets.filter { it.isNotBlank() }.distinct())
    }

    private fun device(): List<Pair<String, String?>> {
        val live = runCatching {
            context.packageManager.getPackageInfo(LIVE_PACKAGE, 0).let { "${it.versionName} (${it.longVersionCode})" }
        }.getOrElse { if (it is PackageManager.NameNotFoundException) "not installed" else null }
        return listOf(
            "App" to "${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE}) ${context.packageName} ${BuildConfig.BUILD_TYPE} ${BuildConfig.CAMERA_BACKEND}",
            "A800S live" to live,
            // Not "Phone": the redaction rules take that label's value for a phone number (dtt_core::redact).
            "Model" to "${Build.MANUFACTURER} ${Build.MODEL}",
            "Android" to "${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})",
        )
    }

    /** This process's own logcat lines (apps see only their own), the newest [LOGCAT_LINES]. */
    private fun logcat(): String? = runCatching {
        val p = ProcessBuilder("logcat", "-d", "-v", "threadtime", "-t", LOGCAT_LINES.toString(), "--pid", Process.myPid().toString())
            .redirectErrorStream(true).start()
        val bytes = p.inputStream.use { s ->
            val out = java.io.ByteArrayOutputStream()
            val buf = ByteArray(16 * 1024)
            while (out.size() < LOGCAT_MAX) {
                val n = s.read(buf, 0, minOf(buf.size, LOGCAT_MAX - out.size()))
                if (n < 0) break
                out.write(buf, 0, n)
            }
            out.toByteArray()
        }
        if (!p.waitFor(5, TimeUnit.SECONDS)) p.destroy()
        bytes.decodeToString().ifBlank { null }
    }.getOrNull()

    override suspend fun saveToDownloads(report: ProblemReport.Report, name: String): String = withContext(Dispatchers.IO) {
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, name)
            put(MediaStore.Downloads.MIME_TYPE, "application/zip")
            put(MediaStore.Downloads.RELATIVE_PATH, "Download/DTT")
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val resolver = context.contentResolver
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: error("Downloads refused the file")
        try {
            resolver.openOutputStream(uri)!!.use { DiagReport.write(it, report.parts, Instant.now()) }
            resolver.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            resolver.delete(uri, null, null)
            throw e
        }
        AppLog.i(TAG, "report saved to Downloads")
        "Download/DTT/$name"
    }

    override suspend fun share(report: ProblemReport.Report, name: String): Intent = withContext(Dispatchers.IO) {
        val dir = File(context.cacheDir, "reports").apply { mkdirs() }
        dir.listFiles()?.forEach { it.delete() } // one report at a time
        val f = File(dir, name)
        f.outputStream().use { DiagReport.write(it, report.parts, Instant.now()) }
        files.share(listOf(f), "application/zip")
    }

    override fun openUrl(url: String) {
        context.startActivity(Intent(Intent.ACTION_VIEW, url.toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    companion object {
        private const val TAG = "DttReport"
        const val CAMERA_BOOTS = 3
        const val CAMERA_TIMEOUT_MS = 60_000L
        private const val LOGCAT_LINES = 3000
        private const val LOGCAT_MAX = 1024 * 1024
        private const val LIVE_HOST = "dtt.a800s"
        private const val LIVE_PACKAGE = LogProvider.LIVE_PACKAGE
    }
}
