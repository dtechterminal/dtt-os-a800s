package dtt.a800s.transfer

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.CameraSide
import dtt.a800s.camera.Clip
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.FileKind
import dtt.a800s.camera.FileSink
import dtt.a800s.connection.CameraSession
import dtt.a800s.connection.ConnectionState
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File
import java.io.IOException
import java.time.Instant
import java.time.ZoneId
import java.util.concurrent.atomic.AtomicLong

/** Where a download ends up: the app's own folder (Library's "Saved on this phone") or the phone's gallery. */
enum class Destination { PHONE, GALLERY }

/** One file of a clip to fetch from the camera. */
data class TransferItem(
    val path: String,
    val name: String,
    val sizeBytes: Long,
    val kind: FileKind,
    val side: CameraSide,
    /** The clip's time, for the gallery's "date taken". */
    val takenAt: Instant?,
) {
    companion object {
        fun of(c: Clip, zone: ZoneId, side: CameraSide? = null): List<TransferItem> =
            c.files.filter { side == null || it.camera == side }.map {
                TransferItem(it.path, it.name, it.sizeBytes, it.kind, it.camera, c.localTime.atZone(zone).toInstant())
            }
    }
}

data class TransferRequest(val id: Long, val items: List<TransferItem>, val destination: Destination) {
    val totalBytes: Long get() = items.sumOf { it.sizeBytes.coerceAtLeast(0) }
}

/** What a finished item left: a file in the app's folder, or a gallery item (its content URI). */
data class SavedItem(val name: String, val file: File?, val galleryUri: String?)

sealed interface TransferStatus {
    val requestId: Long

    data class Running(
        override val requestId: Long,
        val index: Int,
        val count: Int,
        val name: String,
        val side: CameraSide,
        /** 0..1 over the whole request. */
        val fraction: Float,
        /** The camera paused sending while it records (`downloads_throttled`). */
        val throttled: Boolean = false,
        /** The link dropped; waiting for it to come back to resume. */
        val waitingForLink: Boolean = false,
    ) : TransferStatus

    data class Done(override val requestId: Long, val destination: Destination, val saved: List<SavedItem>) : TransferStatus
    data class Failed(override val requestId: Long, val code: String) : TransferStatus
    data class Cancelled(override val requestId: Long) : TransferStatus
}

/** How a user's Save runs. */
enum class TransferPath {
    /** In the screen's view model, as before: stops when the screen goes away. */
    IN_APP,

    /** In [ClipDownloadService], a `connectedDevice` foreground service: survives leaving the app. */
    BACKGROUND_SERVICE,
}

/**
 * Which path a Save takes, by Android version.
 *
 * - **Android 14+ (API 34)**: a foreground service of type `connectedDevice` with a progress
 *   notification and Cancel. Not a user-initiated data transfer job (UIDT): JobScheduler checks a
 *   job's network constraint only against the app's *default* network (AOSP
 *   `ConnectivityController.getNetworkLocked`: the UID's default-network callback), and the
 *   camera's `WifiNetworkSpecifier` network (no `NET_CAPABILITY_INTERNET`) is never a default
 *   network. A UIDT job can therefore never be satisfied by the camera link: with the camera's
 *   specifier it never runs, and without it, it runs (and is stopped) on the phone's internet
 *   network, which has nothing to do with the camera. See app/README.md "Clip downloads".
 * - **Android 10–13**: the existing in-app download.
 * - **Share** always stays in the app: the share sheet opens when the download ends, which needs
 *   the app on screen.
 */
object TransferPolicy {
    const val BACKGROUND_FROM_SDK = 34

    fun path(sdkInt: Int, thenShare: Boolean, serviceAvailable: Boolean = true): TransferPath =
        if (sdkInt >= BACKGROUND_FROM_SDK && !thenShare && serviceAvailable) TransferPath.BACKGROUND_SERVICE else TransferPath.IN_APP
}

/**
 * Downloads a request's files into the app's folder (resuming a partial file: Range + If-Range,
 * API §8.4), then, for [Destination.GALLERY], copies each into MediaStore and removes the app
 * copy it made. A link that drops mid-file is waited for ([linkReady]) and the file resumes.
 */
class ClipTransferRunner(
    private val repo: CameraRepository,
    private val dir: () -> File?,
    private val gallery: GalleryExport?,
    private val galleryFolder: String,
    /**
     * Before each attempt: true at once while connected, else waits for the link (the background
     * service holds it); false when it does not come back in time.
     */
    private val linkReady: suspend () -> Boolean = { true },
    private val maxRetries: Int = 3,
) {
    private val _active = MutableStateFlow(0)

    /** Requests being downloaded now, in the app or the service (a camera update waits for none). */
    val active: StateFlow<Int> = _active.asStateFlow()

    fun run(request: TransferRequest): Flow<TransferStatus> = flow { runCounted(request) }

    private suspend fun kotlinx.coroutines.flow.FlowCollector<TransferStatus>.runCounted(request: TransferRequest) {
        _active.update { it + 1 }
        try {
            runRequest(request)
        } finally {
            _active.update { it - 1 }
        }
    }

    private suspend fun kotlinx.coroutines.flow.FlowCollector<TransferStatus>.runRequest(request: TransferRequest) {
        val id = request.id
        val d = dir()
        if (d == null) {
            emit(TransferStatus.Failed(id, "no_storage"))
            return
        }
        val count = request.items.size
        val total = request.totalBytes.takeIf { it > 0 }
        var doneBytes = 0L
        val saved = mutableListOf<SavedItem>()
        try {
            for ((i, item) in request.items.withIndex()) {
                val fraction = { bytes: Long, of: Long? -> progress(i, count, item, doneBytes, total, bytes, of) }
                emit(TransferStatus.Running(id, i, count, item.name, item.side, fraction(0, null)))
                val out = File(d, item.name)
                val hadWhole = item.sizeBytes > 0 && out.isFile && out.length() == item.sizeBytes
                var tries = 0
                while (true) {
                    if (!linkReady()) throw CameraApiException(ErrorCodes.NOT_CONNECTED, "The camera link did not come back")
                    try {
                        val resume = if (out.exists()) out.length() else 0L
                        repo.download(item.path, FileSink(out), resume).collect { p ->
                            emit(TransferStatus.Running(id, i, count, item.name, item.side, fraction(p.bytes, p.totalBytes), throttled = p.throttled))
                        }
                        break
                    } catch (e: CameraApiException) {
                        if (e.code in FINAL || tries++ >= maxRetries) throw e
                        // Most likely the link dropped: wait for it, then resume from the bytes on the phone.
                        emit(TransferStatus.Running(id, i, count, item.name, item.side, fraction(out.length(), null), waitingForLink = true))
                        delay(RETRY_PAUSE_MS * tries)
                    }
                }
                doneBytes += item.sizeBytes.coerceAtLeast(0)
                saved += if (request.destination == Destination.GALLERY) {
                    val g = gallery ?: throw CameraApiException("not_supported", "No gallery on this phone")
                    val uri = g.export(out, GalleryItem.of(item.name, item.kind, item.takenAt, galleryFolder))
                    // Downloaded only for the gallery: don't keep a second copy in the app's folder.
                    if (!hadWhole) {
                        out.delete()
                        File(d, ".${item.name}.etag").delete()
                    }
                    SavedItem(item.name, null, uri)
                } else {
                    SavedItem(item.name, out, null)
                }
            }
        } catch (e: CameraApiException) {
            emit(TransferStatus.Failed(id, e.code))
            return
        } catch (e: IOException) {
            emit(TransferStatus.Failed(id, "io_error"))
            return
        } catch (e: SecurityException) {
            emit(TransferStatus.Failed(id, "not_allowed"))
            return
        }
        emit(TransferStatus.Done(id, request.destination, saved))
    }

    /** Over the whole request, each file weighted by its size (by count when sizes are unknown). */
    private fun progress(i: Int, count: Int, item: TransferItem, doneBytes: Long, total: Long?, bytes: Long, of: Long?): Float {
        val whole = of?.takeIf { it > 0 } ?: item.sizeBytes.takeIf { it > 0 }
        val part = whole?.let { (bytes.toFloat() / it).coerceIn(0f, 1f) } ?: 0f
        return if (total != null) ((doneBytes + part * item.sizeBytes.coerceAtLeast(0)) / total).coerceIn(0f, 1f)
        else ((i + part) / count).coerceIn(0f, 1f)
    }

    companion object {
        /** Before the 1st, 2nd, 3rd retry: 2, 4, 6 s (a camera that is still there but busy). */
        const val RETRY_PAUSE_MS = 2_000L

        /** Answers that another attempt cannot change. */
        val FINAL = setOf(
            "cancelled", ErrorCodes.NOT_FOUND, ErrorCodes.FILE_IN_USE, ErrorCodes.NOT_SUPPORTED, ErrorCodes.PROTECTED,
            ErrorCodes.AUTH_REQUIRED, ErrorCodes.UNKNOWN_KEY, "revoked", "session_expired", ErrorCodes.INVALID_VALUE,
        )
    }
}

/**
 * The app's transfers: the runner, the queue the background service works through, and the
 * current status, which screens mirror for the requests they started.
 */
class ClipTransfers(
    val runner: ClipTransferRunner,
    private val sdkInt: Int,
    /** Starts [ClipDownloadService]; false when Android refused. Null: no service (tests, live package). */
    private val startService: (() -> Boolean)? = null,
) {
    private val ids = AtomicLong(0)
    private val queue = ArrayDeque<TransferRequest>()
    private val _status = MutableStateFlow<TransferStatus?>(null)
    val status: StateFlow<TransferStatus?> = _status.asStateFlow()

    fun newRequest(items: List<TransferItem>, destination: Destination) = TransferRequest(ids.incrementAndGet(), items, destination)

    fun path(thenShare: Boolean): TransferPath = TransferPolicy.path(sdkInt, thenShare, startService != null)

    /**
     * Queues [request] for the background service and starts it. Call only from a user's tap while
     * the app is on screen: that is what lets Android start the foreground service. False when the
     * service could not start; the caller then runs the request in the app.
     */
    fun startInBackground(request: TransferRequest): Boolean {
        val start = startService ?: return false
        synchronized(queue) { queue.addLast(request) }
        val ok = runCatching { start() }.getOrDefault(false)
        if (!ok) synchronized(queue) { queue.remove(request) }
        return ok
    }

    /** The service's next request, or null when the queue is empty. */
    fun next(): TransferRequest? = synchronized(queue) { queue.removeFirstOrNull() }

    /** Cancel in the notification: the queued requests go too; their screens hear "cancelled". */
    fun dropQueued(): List<TransferRequest> = synchronized(queue) { queue.toList().also { queue.clear() } }

    fun report(s: TransferStatus) {
        _status.value = s
    }
}

/** [ClipTransferRunner]'s link gate on a [CameraSession]: now if connected, else up to [timeoutMs] for the link to come back. */
suspend fun CameraSession.linkReady(timeoutMs: Long = 90_000): Boolean =
    connection.value is ConnectionState.Connected ||
        withTimeoutOrNull(timeoutMs) { connection.first { it is ConnectionState.Connected } } != null
