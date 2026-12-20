package dtt.a800s.diag

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import androidx.core.net.toUri
import java.io.File
import java.io.FileNotFoundException

/**
 * "A800S live" lends its [AppLog] files to the phone app for Report a problem: read-only, by name
 * (`content://dtt.a800s.live.logs/app-0.log`, `app-1.log`). Declared only in the live flavour's
 * manifest, behind the signature permission LIVE_BRIDGE, so only the phone app signed with the
 * same key reads it.
 */
class LogProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw SecurityException("read only")
        val name = uri.lastPathSegment
        if (name !in LogFile.NAMES || uri.pathSegments.size != 1) throw FileNotFoundException(uri.toString())
        val f = File(File(requireNotNull(context).filesDir, LogFile.DIR), name!!)
        if (!f.isFile) throw FileNotFoundException(name)
        return ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun getType(uri: Uri): String = "text/plain"
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0

    companion object {
        const val AUTHORITY = "dtt.a800s.live.logs"
        const val LIVE_PACKAGE = "dtt.a800s.live"

        /**
         * The live package's log, oldest first, at most [max] bytes (the newest kept); null when
         * it is not installed, never ran, or is not ours.
         */
        fun readLive(context: Context, max: Int = 512 * 1024): String? {
            val parts = LogFile.NAMES.reversed().mapNotNull { name ->
                runCatching {
                    context.contentResolver.openInputStream("content://$AUTHORITY/$name".toUri())?.use { it.readBytes() }
                }.getOrNull()
            }
            if (parts.isEmpty()) return null
            val all = parts.fold(ByteArray(0)) { a, b -> a + b }
            val kept = if (all.size > max) all.copyOfRange(all.size - max, all.size) else all
            return kept.decodeToString().let { if (all.size > max) it.substringAfter('\n') else it }
        }
    }
}
