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
