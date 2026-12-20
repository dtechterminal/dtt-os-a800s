package dtt.a800s.transfer

import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.provider.MediaStore
import dtt.a800s.R
import dtt.a800s.camera.FileKind
import dtt.a800s.ui.common.SavedFiles
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.time.Instant
import kotlin.coroutines.coroutineContext

/** Which MediaStore collection a file goes to: clips to Movies, photos (PH) to Pictures. */
enum class GalleryCollection(val topFolder: String) {
    /** `MediaStore.Video`, under Movies/ (`Environment.DIRECTORY_MOVIES`). */
    VIDEO("Movies"),
    /** `MediaStore.Images`, under Pictures/ (`Environment.DIRECTORY_PICTURES`). */
    IMAGE("Pictures"),
}

/**
 * One file for the phone's gallery (A26). No storage permission: on Android 10+ an app may add
 * its own files to the shared collections through MediaStore.
 */
data class GalleryItem(
    val collection: GalleryCollection,
    val displayName: String,
    val mime: String,
    /** `Movies/DTT` or `Pictures/DTT`. */
    val relativePath: String,
    /** When the clip or photo was recorded (the camera's clip time), epoch ms; null when unknown. */
    val dateTakenMs: Long?,
) {
    /**
     * The row to insert: written as pending (`IS_PENDING = 1`), so the gallery and other apps do not
     * see a half-written file; [publishValues] clears it once every byte is there.
     */
    fun pendingValues(): Map<String, Any> = buildMap {
        put(MediaStore.MediaColumns.DISPLAY_NAME, displayName)
        put(MediaStore.MediaColumns.MIME_TYPE, mime)
        put(MediaStore.MediaColumns.RELATIVE_PATH, relativePath)
        // DATE_TAKEN is "datetaken" in both collections (MediaColumns since API 29).
        dateTakenMs?.let { put(MediaStore.MediaColumns.DATE_TAKEN, it) }
        put(MediaStore.MediaColumns.IS_PENDING, 1)
    }

    companion object {
        fun publishValues(): Map<String, Any> = mapOf(MediaStore.MediaColumns.IS_PENDING to 0)

        /**
         * [name] is the camera's file name (`NO20261219-120833-082750F.mp4`); [kind] says clip or
         * photo; [folder] is the app's folder name (the app name, "DTT").
         */
        fun of(name: String, kind: FileKind, takenAt: Instant?, folder: String): GalleryItem {
            val known = SavedFiles.mime(name)
            val collection = if (kind == FileKind.PHOTO || known?.startsWith("image/") == true) GalleryCollection.IMAGE else GalleryCollection.VIDEO
            return GalleryItem(
                collection = collection,
                displayName = name,
                mime = known ?: if (collection == GalleryCollection.IMAGE) "image/jpeg" else "video/mp4",
                relativePath = "${collection.topFolder}/$folder",
                dateTakenMs = takenAt?.toEpochMilli(),
            )
        }
    }
}

/** The few MediaStore calls the gallery save needs; [R] is the row handle (a content URI on a phone). */
interface MediaRows<R> {
    fun insert(collection: GalleryCollection, values: Map<String, Any>): R
    fun output(row: R): OutputStream
    fun update(row: R, values: Map<String, Any>)
    fun delete(row: R)
}

/**
 * Inserts a pending row, writes it, then publishes it. On any failure, a cancel included, the
 * pending row is deleted, so no empty or partial entry is left in the gallery. (MediaStore would
 * also drop an abandoned pending row by itself, but only after about a week.)
 */
class GallerySaver<R>(private val rows: MediaRows<R>) {
    suspend fun save(item: GalleryItem, write: suspend (OutputStream) -> Unit): R {
        val row = rows.insert(item.collection, item.pendingValues())
        try {
            rows.output(row).use { write(it) }
            rows.update(row, GalleryItem.publishValues())
            return row
        } catch (t: Throwable) {
            withContext(NonCancellable) { runCatching { rows.delete(row) } }
            throw t
        }
    }
}

/** Copies a file that is already on the phone into the gallery; returns the new item's URI as text. */
fun interface GalleryExport {
    suspend fun export(file: File, item: GalleryItem): String
}

/** MediaStore on [VOLUME_EXTERNAL_PRIMARY][MediaStore.VOLUME_EXTERNAL_PRIMARY]. */
class AndroidMediaRows(private val resolver: ContentResolver) : MediaRows<Uri> {
    override fun insert(collection: GalleryCollection, values: Map<String, Any>): Uri {
        val target = when (collection) {
            GalleryCollection.VIDEO -> MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            GalleryCollection.IMAGE -> MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        }
        return resolver.insert(target, values.toContentValues()) ?: throw java.io.IOException("MediaStore refused the new item")
    }

    override fun output(row: Uri): OutputStream = resolver.openOutputStream(row, "w") ?: throw java.io.IOException("Couldn't open $row")

    override fun update(row: Uri, values: Map<String, Any>) {
        resolver.update(row, values.toContentValues(), null, null)
    }

    override fun delete(row: Uri) {
        resolver.delete(row, null, null)
    }

    private fun Map<String, Any>.toContentValues() = ContentValues().also { cv ->
        forEach { (k, v) ->
            when (v) {
                is String -> cv.put(k, v)
                is Int -> cv.put(k, v)
                is Long -> cv.put(k, v)
                else -> cv.put(k, v.toString())
            }
        }
    }
}

/** The app's gallery folder, Movies/DTT and Pictures/DTT (the app's name). */
class MediaStoreGallery(context: Context) : GalleryExport {
    private val app = context.applicationContext
    val folder: String = app.getString(R.string.app_name)
    private val saver = GallerySaver(AndroidMediaRows(app.contentResolver))

    override suspend fun export(file: File, item: GalleryItem): String = withContext(Dispatchers.IO) {
        saver.save(item) { out -> file.inputStream().use { copyCancellable(it, out) } }.toString()
    }
}

/** A copy that stops between 256 KiB chunks when the coroutine is cancelled. */
suspend fun copyCancellable(input: InputStream, out: OutputStream): Long {
    val buf = ByteArray(256 * 1024)
    var total = 0L
    while (true) {
        coroutineContext.ensureActive()
        val n = input.read(buf)
        if (n < 0) return total
        out.write(buf, 0, n)
        total += n
    }
}
