package dtt.a800s.media

import android.content.ContentProvider
import android.content.ContentResolver
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import dtt.a800s.diag.AppLog
import java.io.FileNotFoundException
import java.security.SecureRandom
import java.util.concurrent.ConcurrentHashMap
import kotlin.concurrent.thread

/**
 * Serves browse artwork (camera tiles, event thumbnails, status icons) to Android Auto. Its media guide says
 * artwork for browse items must be a local `content://` or `android.resource://` URI, not a
 * bitmap in the item (bitmaps also risk the 1 MB binder limit with a list of thumbnails).
 *
 * The pictures are camera stills, so the provider is only as open as Android Auto needs: each URI
 * carries a random token made at process start, and only Android Auto, the system media UI and
 * this app may read. A caller Android cannot name ([callingPackage] null) is refused unless it is
 * this app's own process (PLAN §11 S14). Pictures live in memory only ([ArtStore]); nothing is
 * written to disk.
 */
class MediaArtProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw SecurityException("read only")
        val caller = callingPackage
        if (!ArtAccess.allowed(caller, Binder.getCallingUid(), Process.myUid(), context?.packageName)) {
            AppLog.w(TAG, "refused artwork to ${caller ?: "uid " + Binder.getCallingUid()}")
            throw SecurityException("not for ${caller ?: "an unidentified caller"}")
        }
        val bytes = ArtStore.get(uri) ?: throw FileNotFoundException(uri.toString())
        val (read, write) = ParcelFileDescriptor.createPipe()
        thread(name = "dtt-art") {
            ParcelFileDescriptor.AutoCloseOutputStream(write).use { it.write(bytes) }
        }
        return read
    }

    override fun getType(uri: Uri): String =
        if (ArtStore.get(uri)?.let { it.size > 4 && it[1] == 'P'.code.toByte() && it[2] == 'N'.code.toByte() } == true) "image/png" else "image/jpeg"
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0

    private companion object {
        const val TAG = "DttMediaArt"
    }
}

/** Who may read artwork from [MediaArtProvider]. */
object ArtAccess {
    /** Android Auto (phone projection) and its media UI process. */
    val READERS = setOf("com.google.android.projection.gearhead", "com.android.systemui")

    /**
     * [caller] is the provider's `callingPackage`, verified by Android against [callingUid]. It is
     * null when Android cannot attribute the call to one package; then only this app's own
     * process ([callingUid] == [myUid]) may read.
     */
    fun allowed(caller: String?, callingUid: Int, myUid: Int, ownPackage: String?): Boolean =
        if (caller == null) callingUid == myUid else caller in READERS || caller == ownPackage
}

/** In-memory artwork by key; a new version gives a new URI so the host reloads it. */
object ArtStore {
    const val AUTHORITY = "dtt.a800s.media.art"
    private const val MAX = 64

    private val token: String = ByteArray(9).also { SecureRandom().nextBytes(it) }.joinToString("") { "%02x".format(it) }
    private val data = ConcurrentHashMap<String, ByteArray>()
    private val order = java.util.concurrent.ConcurrentLinkedQueue<String>()

    /** Stores [jpeg] under [key] (e.g. `camera-rear`) and returns its URI for this [version]. */
    fun put(key: String, version: Long, jpeg: ByteArray): Uri {
        val path = "$key-$version"
        if (data.put(path, jpeg) == null) order.add(path)
        while (order.size > MAX) order.poll()?.let(data::remove)
        return Uri.Builder().scheme(ContentResolver.SCHEME_CONTENT).authority(AUTHORITY).appendPath(token).appendPath(path).build()
    }

    fun get(uri: Uri): ByteArray? {
        val seg = uri.pathSegments
        if (uri.authority != AUTHORITY || seg.size != 2 || seg[0] != token) return null
        return data[seg[1]]
    }
}
