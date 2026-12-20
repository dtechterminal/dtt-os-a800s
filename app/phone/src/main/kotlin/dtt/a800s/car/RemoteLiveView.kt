package dtt.a800s.car

import android.annotation.SuppressLint
import android.content.Context
import android.os.ParcelFileDescriptor
import androidx.core.net.toUri
import dtt.a800s.camera.CameraSide
import dtt.a800s.diag.AppLog
import dtt.a800s.live.LiveFrameSink
import java.io.DataInputStream
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * "A800S live": the live view and car alerts read from the full app over [LiveWire]. The full app
 * holds the camera link and runs the feed; this side only draws and shows the words.
 */
class RemoteLiveView(private val context: Context) {
    val side = MutableStateFlow(CameraSide.REAR)
    private val _status = MutableStateFlow(RearViewStatus())
    val status: StateFlow<RearViewStatus> = _status.asStateFlow()
    private val _line = MutableStateFlow("")
    /** The camera's status line ([CarModel.rearLine]), as the full app words it. */
    val line: StateFlow<String> = _line.asStateFlow()

    fun switchSide() {
        side.value = if (side.value == CameraSide.FRONT) CameraSide.REAR else CameraSide.FRONT
    }

    /** Runs until cancelled. [visible]: the car surface exists and the screen is started. */
    suspend fun run(visible: Flow<Boolean>, sink: LiveFrameSink) {
        combine(visible, side) { v, s -> v to s }.distinctUntilChanged().collectLatest { (v, s) ->
            _status.value = RearViewStatus(s)
            if (!v) awaitCancellation()
            while (true) {
                val why = read(LiveWire.feedPath(s)) { r ->
                    when (r) {
                        is LiveWire.Rec.Frame -> sink.onFrame(r.frame)
                        LiveWire.Rec.SinkStop -> sink.stop()
                        is LiveWire.Rec.Status -> _status.value = RearViewStatus(s, r.live, r.note, r.still)
                        is LiveWire.Rec.Line -> _line.value = r.text
                        else -> Unit
                    }
                }
                sink.stop()
                _status.value = RearViewStatus(s, live = false, note = why)
                delay(RETRY_MS)
            }
        }
    }

    /** Car alerts and toasts for as long as the car session lives; also holds the camera link. */
    suspend fun session(on: (LiveWire.Rec) -> Unit) {
        while (true) {
            read(LiveWire.SESSION) { r -> if (r !is LiveWire.Rec.Ping) withContext(Dispatchers.Main) { on(r) } }
            delay(RETRY_MS)
        }
    }

    /** Lock clip, by the full app. The text to show (its result or why not). */
    suspend fun mark(): String = withContext(Dispatchers.IO) {
        try {
            context.contentResolver.call("content://${LiveWire.AUTHORITY}".toUri(), LiveWire.MARK, null, null)?.getString(LiveWire.TEXT)
        } catch (e: Exception) {
            AppLog.w(TAG, "mark: $e")
            null
        } ?: UNREACHABLE
    }

    /**
     * Reads [path] until it ends. Returns why it ended, as words for the car screen. Blocking
     * reads can't be cancelled, so a cancelled reader closes the pipe; the full app's
     * [LiveWire.Rec.Ping] wakes the read within [LiveWire.PING_MS] to notice.
     */
    @SuppressLint("Recycle") // closed by the stream's use {} below, or by the closer on cancel
    private suspend fun read(path: String, on: suspend (LiveWire.Rec) -> Unit): String = coroutineScope {
        val pfd = try {
            withContext(Dispatchers.IO) { context.contentResolver.openFileDescriptor("content://${LiveWire.AUTHORITY}/$path".toUri(), "r") }
        } catch (e: SecurityException) {
            AppLog.w(TAG, "open $path: $e")
            return@coroutineScope MISMATCH
        } catch (e: Exception) {
            AppLog.w(TAG, "open $path: $e")
            return@coroutineScope UNREACHABLE
        } ?: return@coroutineScope UNREACHABLE
        val closer = launch {
            try { awaitCancellation() } finally { runCatching { pfd.close() } }
        }
        try {
            withContext(Dispatchers.IO) {
                DataInputStream(ParcelFileDescriptor.AutoCloseInputStream(pfd).buffered(256 shl 10)).use { inp ->
                    while (true) on(LiveWire.read(inp) ?: break)
                }
            }
            UNREACHABLE
        } catch (e: java.io.IOException) {
            AppLog.w(TAG, "read $path: $e")
            UNREACHABLE
        } finally {
            closer.cancel()
        }
    }

    companion object {
        private const val TAG = "DttLiveRemote"
        private const val RETRY_MS = 2_000L
        /** The full app isn't installed, was force-stopped, or is restarting. */
        const val UNREACHABLE = "Open the A800S app on your phone"
        /** Installed from different builds (another signing key). */
        const val MISMATCH = "Install both A800S apps from the same release"
    }
}
