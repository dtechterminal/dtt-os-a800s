package dtt.a800s.ui.common

import android.content.ClipData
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
    /** The Viewer's copies of clips to play (ui/library/PlayCache.kt); the system may clear them. */
    val playback: File get() = File(context.cacheDir, "play").apply { mkdirs() }

    fun sink(file: File): ByteSink = FileSink(file)

    /** Opens a saved clip or photo in the phone's player or gallery (offline Library, A35). */
    fun open(file: File): Intent {
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.files", file)
        return Intent(Intent.ACTION_VIEW).setDataAndType(uri, SavedFiles.mime(file.name))
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    /**
     * The share sheet for [files]. The read grant is explicit: the URIs go in [ClipData] as well
     * as `EXTRA_STREAM`, with `FLAG_GRANT_READ_URI_PERMISSION`, so `createChooser` carries the
     * grant to the chooser and the chosen app. Android has so far copied `EXTRA_STREAM` into
     * ClipData itself for ACTION_SEND; this does not rely on that (Android 18 readiness).
     */
    fun share(files: List<File>, mime: String): Intent {
        val uris = ArrayList(files.map { FileProvider.getUriForFile(context, "${context.packageName}.files", it) })
        val send = if (uris.size == 1) {
            Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris[0])
        } else {
            Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
        }
        send.type = SavedFiles.shareMime(files.map { it.name }, mime)
        if (uris.isNotEmpty()) {
            send.clipData = ClipData.newRawUri(null, uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
        }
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

    /**
     * One type for the share sheet: the files' own type when they agree (a photo is not
     * `video/mp4`), the "video" or "image" wildcard for a mix within one kind, else any type.
     * [fallback] for names without a known type.
     */
    fun shareMime(names: List<String>, fallback: String): String {
        val types = names.map { mime(it) ?: fallback }.distinct()
        return when {
            types.isEmpty() -> fallback
            types.size == 1 -> types[0]
            types.all { it.startsWith("video/") } -> "video/*"
            types.all { it.startsWith("image/") } -> "image/*"
            else -> "*/*"
        }
    }

    fun mime(name: String): String? = when (name.substringAfterLast('.', "").lowercase()) {
        "mp4", "mov" -> "video/mp4"
        "jpg", "jpeg" -> "image/jpeg"
        "ts" -> "video/mp2t"
        else -> null
    }
}
