package dtt.a800s.ui.common

import android.content.Context
import android.content.Intent
import android.os.Environment
import androidx.core.content.FileProvider
import dtt.a800s.camera.ByteSink
import dtt.a800s.camera.FileSink
import java.io.File

/**
 * Where downloads and Incident packs go: app-specific storage (no storage permission), shared with
 * other apps only through the FileProvider and the share sheet.
 */
class DeviceFiles(private val context: Context) {
    val downloads: File get() = File(context.getExternalFilesDir(Environment.DIRECTORY_MOVIES) ?: context.filesDir, "DTT").apply { mkdirs() }
    val packs: File get() = File(context.cacheDir, "packs").apply { mkdirs() }
    /** Performance result cards and CSV/VBO exports, before they go to the share sheet. */
    val perf: File get() = File(context.cacheDir, "perf").apply { mkdirs() }

    fun sink(file: File): ByteSink = FileSink(file)

    /** Opens a saved clip or photo in the phone's player or gallery (offline Library, A35). */
    fun open(file: File): Intent {
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.files", file)
        return Intent(Intent.ACTION_VIEW).setDataAndType(uri, SavedFiles.mime(file.name))
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    fun share(files: List<File>, mime: String): Intent {
        val uris = ArrayList(files.map { FileProvider.getUriForFile(context, "${context.packageName}.files", it) })
        val send = if (uris.size == 1) {
            Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris[0])
        } else {
            Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
        }
        send.type = mime
        send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        return Intent.createChooser(send, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}

/** Clips and photos already saved to the phone ([DeviceFiles.downloads]); they play without the camera. */
object SavedFiles {
    data class Saved(val file: File, val name: String, val bytes: Long, val modifiedMs: Long)

    /** Newest first; partial downloads (empty files) and anything that isn't a clip or photo left out. */
    fun list(dir: File?): List<Saved> = dir?.listFiles().orEmpty()
        .filter { it.isFile && it.length() > 0 && mime(it.name) != null }
        .map { Saved(it, it.name, it.length(), it.lastModified()) }
        .sortedByDescending { it.modifiedMs }

    fun mime(name: String): String? = when (name.substringAfterLast('.', "").lowercase()) {
        "mp4", "mov" -> "video/mp4"
        "jpg", "jpeg" -> "image/jpeg"
        "ts" -> "video/mp2t"
        else -> null
    }
}
